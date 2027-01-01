"""ARM daemon installs need a release carrying both native server images.

The shell checks use a staged helper stand-in. The native cases run the
installer helper against a local release server and a scripted Docker CLI.
Client-only installs and Intel machines need no server image check.
"""
from __future__ import annotations

import json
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
SH_SCRIPTS = ["install-native.sh"]
PS_SCRIPTS = ["install-native.ps1"]


@pytest.fixture(params=SH_SCRIPTS)
def sh_script(request):
    return request.param


@pytest.fixture(params=PS_SCRIPTS)
def ps_script(request):
    return request.param


def _run_sh(tmp_path: Path, script_name: str, kernel: str, machine: str, *, client_only: str = "",
            staged: str = "", ready: bool = False) -> subprocess.CompletedProcess:
    body = "\n".join([
        "set -euo pipefail",
        f'uname() {{ case "$1" in -s) echo {kernel} ;; -m) echo {machine} ;; esac; }}',
        f"CLIENT_ONLY='{client_only}'",
        f"NATIVE_STAGED='{staged}'",
        "repo=/repo",
        "native_stage() { NATIVE_STAGED=client; }",
        'native_helper() { [[ "$*" == "engine arm-images --repo /repo" ]] || exit 99; '
        + ('echo ready; }' if ready else 'echo unsupported; }'),
        "native_dir=/home/user/.pseudolife-mcp/downloads/9.8.7",
        _block(script_name),
        'echo "PASSED THE BLOCK"',
    ])
    script = tmp_path / "arch.sh"
    script.write_text(body, encoding="utf-8", newline="\n")
    return subprocess.run([BASH, script.as_posix()], capture_output=True, text=True, timeout=60)


def _run_ps(tmp_path: Path, script_name: str, platform: str | None, *, client_only: bool = False,
            staged: bool = False, ready: bool = False) -> subprocess.CompletedProcess:
    value = "$null" if platform is None else f"'{platform}'"
    stage = r"'C:\stage\pseudolife-mcp.exe'" if staged else "$null"
    body = "\n".join([
        "$ErrorActionPreference = 'Stop'",
        f"function Get-DaemonHostPlatform {{ return {value} }}",
        "function Remove-NativeStage { Write-Output 'STAGE REMOVED' }",
        f"$ClientOnly = ${str(client_only).lower()}",
        f"$script:nativeStaged = {stage}",
        "$repo='/repo'",
        "function Initialize-NativeClient { $script:nativeStaged='client' }",
        "function Invoke-NativeHelper { if (($args -join ' ') -ne 'engine arm-images --repo /repo') { exit 99 } "
        + "$global:LASTEXITCODE=0; return " + ("'ready' }" if ready else "'unsupported' }"),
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
    assert "the download in " in line
    assert "Python" not in line and "Docker Desktop" not in line


@pytest.mark.skipif(BASH is None, reason="needs a working bash")
@pytest.mark.parametrize("kernel, machine, client_only", [
    ("Linux", "aarch64", "1"),    # client-only on arm64: the client runs there
    ("Linux", "x86_64", ""),      # the published images' platform
    ("Darwin", "x86_64", ""),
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
    assert "the download in " in line
    assert "Python" not in line


@pytest.mark.skipif(PWSH is None, reason="needs PowerShell 7")
@pytest.mark.parametrize("platform, client_only", [
    ("Linux Arm64", True),       # client-only on arm64: the client runs there
    ("Linux X64", False),
    (None, False),               # Windows
    ("macOS X64", False),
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


@pytest.mark.parametrize("script", ["install.sh", "install.ps1"])
def test_the_wrappers_carry_no_copy_of_the_block(script):
    # The wrappers only run the native installer, which carries the check.
    assert START not in (ROOT / "ops" / script).read_text(encoding="utf-8")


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
    if os.name == "nt":
        assert line == "VALUE="
    elif sys.platform == "darwin":
        assert line in ("VALUE=macOS X64", "VALUE=macOS Arm64")
    else:
        assert line in ("VALUE=Linux X64", "VALUE=Linux Arm64"), line


@pytest.mark.skipif(BASH is None, reason="needs a working bash")
@pytest.mark.parametrize("kernel, machine", [("Linux", "aarch64"), ("Darwin", "arm64")])
def test_sh_arm_needs_the_selected_releases_images(tmp_path, sh_script, kernel, machine):
    assert _run_sh(tmp_path, sh_script, kernel, machine, ready=True).returncode == 0
    assert _run_sh(tmp_path, sh_script, kernel, machine).returncode == 1


@pytest.mark.skipif(PWSH is None, reason="needs PowerShell 7")
@pytest.mark.parametrize("platform", ["Linux Arm64", "macOS Arm64"])
def test_ps_arm_needs_the_selected_releases_images(tmp_path, ps_script, platform):
    assert _run_ps(tmp_path, ps_script, platform, ready=True).returncode == 0
    assert _run_ps(tmp_path, ps_script, platform).returncode == 1


@pytest.mark.parametrize("fault", [
    "", "amd64", "wrong-daemon", "wrong-postgres", "old-release",
    "cached", "pruned", "pull-failed", "wrong-cache", "inspect-failed", "old-accepted",
])
def test_native_arm_prepare_checks_what_a_first_install_pulls(tmp_path, fault):
    from functools import partial
    from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
    from threading import Thread

    from tests.native_helper_standin import require_native_binary
    from tests.test_installer_engine_native import _fake_docker, _fixture_repo
    from tests.test_installer_existing_upgrade_native import _fixture_env

    binary = require_native_binary()
    repo = _fixture_repo(tmp_path, "1.2.3")
    (repo / "ops").mkdir()
    (repo / "ops" / "docker-compose.yml").write_text("services: {}\n", encoding="utf-8")
    config = {"services": {"pseudolife-pg": {
        "image": "pseudolife-pg:18", "build": {"context": str(repo / "ops"), "dockerfile": "Dockerfile.pg"},
        "volumes": [{"type": "volume", "source": "bank", "target": "/var/lib/postgresql"}],
    }}, "volumes": {"bank": {"name": "the-bank"}}}
    calls = tmp_path / "calls"
    env = _fixture_env(tmp_path / "env")
    env["PSEUDOLIFE_MCP_DATA_DIR"] = str(tmp_path / "data")
    daemon = "ghcr.io/pseudogiant-xr/pseudolife-daemon-rust"
    pg = "ghcr.io/pseudogiant-xr/pseudolife-pg"
    digests = {"pseudolife-daemon-rust": "sha256:" + "1" * 64, "pseudolife-pg": "sha256:" + "2" * 64}
    marker = {"version": "1.2.3", "commit": "3" * 40, "images": digests}
    if fault != "old-release":
        marker["platforms"] = ["linux/amd64", "linux/arm64"]
    assets = tmp_path / "assets"
    (assets / "v1.2.3").mkdir(parents=True)
    (assets / "v1.2.3" / "RELEASE-READY.json").write_text(json.dumps(marker), encoding="utf-8")
    overlay_path = tmp_path / "data/update-engine/docker-compose.engine-installer.yml"
    labels = None
    rerun = fault not in ("", "amd64", "wrong-daemon", "wrong-postgres", "old-release")
    missing = daemon if fault in ("pruned", "pull-failed") else None
    if rerun:
        version = "1.2.2" if fault == "old-accepted" else "1.2.3"
        if fault == "old-accepted":
            old = dict(marker, version=version)
            del old["platforms"]
            (assets / "v1.2.2").mkdir()
            (assets / "v1.2.2" / "RELEASE-READY.json").write_text(json.dumps(old), encoding="utf-8")
        labels = {"org.pseudolife.engine": "rust", "org.pseudolife.release": version,
                  "org.pseudolife.activation": "accepted"}
        image = f"{daemon}:{version}"
        accepted = tmp_path / "data/update-engine/docker-compose.release-accepted.json"
        accepted.parent.mkdir(parents=True)
        record = json.dumps({"services": {"pseudolife-daemon": {"image": image, "labels": labels}}})
        accepted.write_text(record, encoding="utf-8")
        overlay_path.write_text("# last working overlay", encoding="utf-8")
    # A stopped container still has its labels. A removed one has only the record.
    env["PSEUDOLIFE_DOCKER"] = _fake_docker(tmp_path, None if missing else labels, calls)
    script = tmp_path / "fake_docker.py"
    stub = script.read_text(encoding="utf-8").split("sys.exit('fake docker:")[0]
    script.write_text(stub + f"""
if sys.argv[1] == "info":
    print("aarch64")
elif sys.argv[1] == "compose":
    print({json.dumps(config)!r})
elif sys.argv[1] == "inspect" and sys.argv[-1] == "pseudolife-mcp-postgres":
    print({f"{pg}:18-1.2.3"!r}) if {rerun} else sys.exit("No such object: pseudolife-mcp-postgres")
elif sys.argv[1] == "inspect":
    print(json.dumps([{{"Config": {{"Labels": labels}}, "State": {{"Running": False}}}}]))
elif sys.argv[1] == "pull" and {fault!r} in ("cached", "pull-failed"):
    sys.exit("registry unavailable")
elif sys.argv[1] == "exec":
    sys.exit(1)
elif sys.argv[1:3] == ["image", "inspect"] and sys.argv[-1] == "pseudolife-pg:18":
    sys.exit("No such image")
elif sys.argv[1:3] == ["image", "inspect"]:
    repo = sys.argv[-1].split("@")[0].split(":")[0]
    if {fault!r} == "inspect-failed":
        sys.exit("cannot connect to Docker")
    if repo in ({missing!r}, {None if rerun else pg!r}) and "docker|pull " + repo not in open({str(calls)!r}).read():
        sys.exit("No such image")
    digest = {digests!r}[repo.split("/")[-1]]
    if repo == {daemon!r} and {fault!r} in ("wrong-daemon", "wrong-cache"):
        digest = "sha256:" + "4" * 64
    if repo == {pg!r} and {fault!r} == "wrong-postgres":
        digest = "sha256:" + "4" * 64
    print("linux/{'amd64' if fault == 'amd64' else 'arm64'}", json.dumps([repo + "@" + digest]))
elif sys.argv[1] not in ("volume", "pull", "run"):
    sys.exit(1)
""", encoding="utf-8")
    with ThreadingHTTPServer(("127.0.0.1", 0), partial(SimpleHTTPRequestHandler, directory=assets)) as http:
        env["PSEUDOLIFE_RELEASE_BASE_URL"] = f"http://127.0.0.1:{http.server_port}"
        thread = Thread(target=http.serve_forever, args=(0.02,))
        thread.start()
        try:
            def run(*args):
                return subprocess.run([str(binary), "installer", "engine", *args, "--repo", str(repo)],
                                      env=env, capture_output=True, text=True, timeout=60)
            probe = run("arm-images")
            proc = run("prepare", "--engine", "rust")
        finally:
            http.shutdown()
            thread.join()
    assert probe.returncode == 0, probe.stderr
    assert probe.stdout.strip() == ("unsupported" if fault == "old-release" else "ready")
    log = calls.read_text(encoding="utf-8")
    # PostgreSQL's image is pulled once, for a first install; a rerun keeps the one it runs.
    assert log.count(f"docker|pull {pg}:18-1.2.3") == (1 if fault in ("", "wrong-postgres") else 0), log
    if rerun:
        assert accepted.read_text(encoding="utf-8") == record
        pulls = [line for line in log.splitlines() if line.startswith("docker|pull ")]
        if fault == "old-accepted":
            assert "1.2.2" in proc.stderr and "pseudolife-mcp update" in proc.stderr, proc.stderr
            assert "stopped" in proc.stderr and "original deployment" in proc.stderr
        expected = [f"docker|pull {missing}:1.2.3"] if missing else []
        assert pulls == expected
    if fault not in ("", "cached", "pruned"):
        assert proc.returncode == 1 and proc.stdout == "", (proc, log)
        assert "docker|run" not in log or fault == "wrong-postgres", log
        assert ("docker|volume create" not in log) or fault == "wrong-postgres"
        if rerun:
            assert overlay_path.read_text(encoding="utf-8") == "# last working overlay"
        else:
            assert ("docker|pull" not in log) == (fault == "old-release")
        return
    assert proc.returncode == 0, (proc.stderr, log)
    overlay = overlay_path.read_text(encoding="utf-8")
    # PostgreSQL may still depend on this file for a rollback after a
    # daemon-only update. Even a prepare interrupted here must leave it alone.
    assert "pseudolife-pg" not in overlay
    assert overlay.count("platform: linux/arm64") == 1
    assert overlay.count("build: !reset null") == 1
    tag = f"{daemon}:1.2.3"
    assert f'image: "{tag}"' in overlay
    if rerun:
        assert '"org.pseudolife.activation": "accepted"' in overlay
        checks = [line for line in log.splitlines() if line.startswith("docker|image inspect ")
                  and line.endswith(f" {tag}")]
        assert checks
        if missing:
            assert log.index(checks[0]) < log.index(pulls[0]) < log.rindex(checks[-1])
    else:
        assert log.index(f"docker|pull {daemon}") < log.index("docker|run")
