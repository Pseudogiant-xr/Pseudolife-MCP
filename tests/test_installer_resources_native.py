"""Read-only installer checks in the native installers (ops/install-native.*,
ops/preflight-native.*), with fixture Docker inventories, never host Docker.

The Docker ownership check itself (`pseudolife-mcp installer preflight-check`)
is tested in rust/shim/src/cli/installer/preflight_tests.rs.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys

import pytest

ROOT = Path(__file__).resolve().parents[1]


def container(name="daemon", *, project="pseudolife-mcp", running=True,
              volume="pseudolife-mcp-bank", password="fixture-password"):
    return {"Id": f"fixture-{name}", "Name": f"/pseudolife-mcp-{name}",
            "Config": {"Labels": {"com.docker.compose.project": project},
                       "Env": [f"POSTGRES_PASSWORD={password}"]},
            "State": {"Running": running},
            "Mounts": [{"Type": "volume", "Name": volume}],
            "HostConfig": {"PortBindings": {"8765/tcp": [{"HostPort": "8765"}]}},
            "NetworkSettings": {"Networks": {"pseudolife-mcp_default": {"IPAddress": "10.0.0.2"}},
                                "Ports": {"8765/tcp": [{"HostPort": "8765"}]}}}


def test_ps_volume_creation_consumes_resolved_names_and_stops_on_failure(tmp_path):
    from tests.test_installer_client_only_ps_native import _PowerShell, _output, _q
    text = (ROOT / "ops/install-native.ps1").read_text(encoding="utf-8")
    block = text.split("# >>> volumes >>>\n", 1)[1].split("# <<< volumes <<<", 1)[0]
    # Creation runs in its own block, after the engine stage can refuse.
    block += text.split("# >>> create volumes >>>\n", 1)[1].split("# <<< create volumes <<<", 1)[0]
    ps = _PowerShell(tmp_path)
    proc = ps.run(
        "$ClientOnly=$false\n$envFile='fixture.env'\n"
        # The native client's volume-names step, answering resolved names.
        "function Invoke-NativeHelper {\n"
        "    if ($args[0] -eq 'backup-job') { return }\n"
        "    if ($args[0] -ne 'volume-names') { throw \"unexpected native step $($args[0])\" }\n"
        "    'custom-bank'; 'custom-state'; $global:LASTEXITCODE=0\n"
        "}\n"
        + ps.stub_function("docker", "if ($args[1] -eq 'ls') { $global:LASTEXITCODE=0 } else { $global:LASTEXITCODE=1 }")
        + block + "\n'CONTINUED'\n")
    assert proc.returncode != 0
    assert "Could not create volume custom-bank" in _output(proc)
    assert ps.logged() == ["docker|volume ls --format {{.Name}}", "docker|volume create --label org.pseudolife.created-by=installer custom-bank"]
    assert "CONTINUED" not in _output(proc)


@pytest.mark.parametrize("script", ["preflight-native.sh", "preflight-native.ps1"])
def test_preflight_refuses_a_foreign_stack_before_install_can_continue(tmp_path, script):
    """Run the actual preflight stage with fixture Docker, on both native shells."""
    from tests.installer_fragments import _bash_variants
    from tests.test_installer_client_only_native import _Shell, _stub
    from tests.test_installer_client_only_ps_native import _PowerShell, _output, _q

    from tests.native_helper_standin import require_native_binary

    client = require_native_binary()
    text = (ROOT / "ops" / script).read_text(encoding="utf-8")
    start = text.index("# -- ports" if script.endswith(".ps1") else "# ── ports")
    finish = text.index("# -- git" if script.endswith(".ps1") else "# ── git", start)
    block = text[start:finish]
    fixture = tmp_path / "repo/ops"
    fixture.mkdir(parents=True)
    # The native client the block runs (PSEUDOLIFE_NATIVE_CLI) is the built
    # one; the docker it finds on PATH supplies read-only replies from a
    # fixture inventory, so no child reaches the host Docker socket.
    inventory = [container(project="user-stack", running=False)]
    docker_script = tmp_path / "fake_docker.py"
    docker_script.write_text(
        "import json, sys\n"
        "args = sys.argv[1:]\n"
        f"inventory = json.loads({json.dumps(json.dumps(inventory))})\n"
        "if args[:2] == ['ps', '-a']:\n"
        "    print('\\n'.join(c['Id'] for c in inventory)); sys.exit(0)\n"
        "if args[:1] == ['inspect']:\n"
        "    print(json.dumps(inventory)); sys.exit(0)\n"
        "if args[:1] == ['compose'] and '--environment' in args:\n"
        "    sys.exit(0)\n"
        "sys.exit('fake docker: unexpected call ' + ' '.join(args))\n", encoding="utf-8")

    def install_docker(directory):
        if os.name == "nt":
            (directory / "docker.cmd").write_text(f'@"{sys.executable}" "{docker_script}" %*\r\n', encoding="utf-8")
        else:
            _stub(directory / "docker", f'exec "{sys.executable}" "{docker_script}" "$@"\n')

    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        install_docker(bin_dir)
        proc = ps.run(
            f"$PSScriptRoot='{_q(fixture)}'\n"
            f"$env:PSEUDOLIFE_NATIVE_CLI = '{_q(client)}'\n"
            "function Get-NetTCPConnection { }\nfunction Ok {}\nfunction Warn {}\n"
            "function Fail { throw $args[0] }\n" + block + "\n'CONTINUED'\n",
            extra_env={"PATH": str(bin_dir)})
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        install_docker(shell.bin)
        block = block.replace('preflight_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"',
                              f"preflight_dir='{shell.path(fixture)}'")
        proc = shell.run(
            f"preflight_dir='{shell.path(fixture)}'\n"
            f"export PSEUDOLIFE_NATIVE_CLI='{shell.path(client)}'\n"
            "ok() { :; }; warn() { :; }; fail() { exit 1; }\n"
            + block + "\necho CONTINUED\n")
        output = proc.stdout + proc.stderr
    assert proc.returncode != 0, output
    assert "CONTINUED" not in output
    assert ("FAIL Container pseudolife-mcp-daemon belongs to another stack (Compose project: user-stack). "
            "Use that stack's own compose file") in output, output


@pytest.mark.parametrize("project", ["user-stack", "", "pseudolife-mcp"])
@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_extractor_removal_rechecks_project_and_uses_verified_id(tmp_path, script, project):
    from tests.native_client_stub import HELPER_PS, HELPER_SH
    from tests.installer_fragments import _bash_variants
    from tests.test_installer_client_only_native import _Shell, _stub
    from tests.test_installer_client_only_ps_native import _PowerShell, _output, _q

    text = (ROOT / "ops" / script).read_text(encoding="utf-8")
    block = text.split("# >>> sidecar override >>>\n", 1)[1].split("# <<< sidecar override <<<", 1)[0]
    override = tmp_path / "override.yml"
    marker = "# fixture managed override"
    override.write_text(marker + "\n")
    identifier = "a" * 64
    # The override is written through the installer's own state step, which
    # the sliced block's stand-in sends to the built native client.
    from tests.native_helper_standin import require_native_binary
    native = {"PSEUDOLIFE_NATIVE_TEST_BINARY": str(require_native_binary())}
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        proc = ps.run(
            ps.stub_function("docker", "if ($args[0] -eq 'inspect') { "
                             f"'{identifier} {project}'" + " }\n$global:LASTEXITCODE=0")
            + f"$ClientOnly=$false\n$overrideFile='{_q(override)}'\n"
            f"$OverrideMarker='{marker}'\n$LegacyOverrideMarker='old'\n$LegacyShimOverrideMarker='older'\n"
            "function Test-ExtractorDisablesSidecar { $true }\n" + HELPER_PS + block, extra_env=native)
        output, calls = _output(proc), ps.logged()
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        _stub(shell.bin / "docker", 'printf "docker|%s\\n" "$*" >>"$CALL_LOG"\n'
              f'if [ "$1" = inspect ]; then echo "{identifier} {project}"; fi\n')
        proc = shell.run(f"CLIENT_ONLY=''\noverride_file='{shell.path(override)}'\n"
                         f"OVERRIDE_MARKER='{marker}'\nLEGACY_OVERRIDE_MARKER=old\nLEGACY_SHIM_OVERRIDE_MARKER=older\n"
                         "extractor_disables_sidecar() { return 0; }\n" + HELPER_SH
                         + next(line for line in text.splitlines() if line.startswith("installer_state() {"))
                         + "\n" + block, extra_env=native)
        output, calls = proc.stdout + proc.stderr, shell.logged()
    assert proc.returncode == 0, output
    removed = [call for call in calls if call.startswith("docker|rm")]
    assert removed == ([f"docker|rm -f {identifier}"] if project == "pseudolife-mcp" else [])


@pytest.mark.parametrize("script,preflight", [
    ("install-native.sh", '"$repo/ops/preflight-native.sh"'),
    ("install-native.ps1", '& (Join-Path $PSScriptRoot "preflight-native.ps1")'),
])
def test_preflight_precedes_every_local_mutation(script, preflight):
    text = (ROOT / "ops" / script).read_text(encoding="utf-8")
    assert text.count(preflight) == 1
    at = text.index(preflight)
    assert at < text.index("docker volume create")
    assert at < text.index("# >>> mint token >>>")
    assert at < text.index("# >>> sidecar override >>>")


def test_resolved_volume_names_are_the_only_values_printed(tmp_path):
    # The volume-names step prints the two names Compose resolved from
    # ops/.env, and nothing else it resolved (a password stays unprinted).
    from tests.native_helper_standin import require_native_binary
    from tests.test_installer_existing_upgrade_native import _fixture_env

    binary = require_native_binary()
    repo = tmp_path / "repo"
    (repo / "ops").mkdir(parents=True)
    env_file = repo / "ops" / ".env"
    env_file.write_text('PSEUDOLIFE_BANK_VOLUME="custom-bank"\nPSEUDOLIFE_STATE_VOLUME=${STATE_NAME}\n'
                        "POSTGRES_PASSWORD=fixture-private\n", encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    calls = tmp_path / "docker-calls.txt"
    docker_script = tmp_path / "fake_docker.py"
    # What `docker compose config --environment` prints once it resolved them.
    docker_script.write_text(
        "import sys\n"
        f"open({str(calls)!r}, 'a', encoding='utf-8').write(' '.join(sys.argv[1:]) + chr(10))\n"
        "if sys.argv[1:2] == ['compose'] and sys.argv[-2:] == ['config', '--environment']:\n"
        "    print('PSEUDOLIFE_BANK_VOLUME=custom-bank')\n"
        "    print('PSEUDOLIFE_STATE_VOLUME=custom-state')\n"
        "    print('POSTGRES_PASSWORD=fixture-private')\n"
        "    sys.exit(0)\n"
        "sys.exit('fake docker: unexpected call')\n", encoding="utf-8")
    if os.name == "nt":
        (bin_dir / "docker.cmd").write_text(f'@"{sys.executable}" "{docker_script}" %*\r\n', encoding="utf-8")
    else:
        launcher = bin_dir / "docker"
        launcher.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{docker_script}" "$@"\n', encoding="utf-8")
        launcher.chmod(0o755)
    env = _fixture_env(tmp_path / "env")
    env["PATH"] = str(bin_dir)
    proc = subprocess.run([str(binary), "installer", "volume-names", "--repo", str(repo), "--env-file", str(env_file)],
                          capture_output=True, text=True, timeout=60, env=env, check=False)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == "custom-bank\ncustom-state\n"
    assert "fixture-private" not in proc.stdout + proc.stderr
    [call] = calls.read_text(encoding="utf-8").splitlines()
    assert f"--env-file {env_file}" in call
