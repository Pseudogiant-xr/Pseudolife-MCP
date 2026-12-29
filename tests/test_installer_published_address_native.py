"""The installers wait for the daemon where Docker publishes it.

An override file can publish the daemon's container on another port or at
another address of this computer. The installers asked for its health at
127.0.0.1:8765 all the same, and ended with exit 1 although it was healthy.
Blocks run extracted from ops/install-native.sh and ops/install-native.ps1
with stub commands.
"""
from __future__ import annotations

import pytest

from tests.test_installer_client_only_native import BASH, ROOT, _Shell, _stub
from tests.test_installer_client_only_ps_native import _PowerShell, _output

DEFAULT = "http://127.0.0.1:8765"
PUBLISHED = [
    ("127.0.0.1:8765", DEFAULT),
    ("127.0.0.1:8766", "http://127.0.0.1:8766"),
    ("0.0.0.0:8766\n[::]:8766", "http://127.0.0.1:8766"),
    ("192.0.2.20:8765\n127.0.0.1:8765", DEFAULT),
    ("192.0.2.20:8765", "http://192.0.2.20:8765"),
    ("[::]:8766", "http://[::1]:8766"),
    # Docker says nothing: no container, or one that restarts.
    ("", DEFAULT),
    ("no public port '8765/tcp' published", DEFAULT),
]


def _wait(script: str) -> str:
    """From where the address is read to the line that names it."""
    text = (ROOT / "ops" / script).read_text(encoding="utf-8")
    text = text.split("# >>> published address >>>\n", 1)[1]
    return text.split("    # >>> engine record >>>\n", 1)[0]


@BASH
@pytest.mark.parametrize("published,origin", PUBLISHED)
def test_sh_waits_where_docker_publishes_the_daemon(bash, tmp_path, published, origin):
    shell = _Shell(bash, tmp_path)
    _stub(shell.bin / "docker", '[ "$*" = "port pseudolife-mcp-daemon 8765/tcp" ] || exit 9\n'
                                '[ -n "$PUBLISHED" ] || exit 1\nprintf \'%s\\n\' "$PUBLISHED"\n')
    # Only the published address answers.
    _stub(shell.bin / "curl", 'case "$*" in *" $ORIGIN/health") printf \'{"status": "ok", "ready": true}\' ;; *) exit 7 ;; esac\n')
    proc = shell.run("CLIENT_ONLY=''\nCOMPOSE_ENGINE=rust\nsleep() { exit 3; }\n"
                     + _wait("install-native.sh") + "fi\n", strict="set -euo pipefail",
                     extra_env={"PUBLISHED": published, "ORIGIN": origin})
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert f"STEP: Healthy: {origin}/health (Console: {origin}/ui/)" in proc.stdout


@pytest.mark.parametrize("published,origin", PUBLISHED)
def test_ps_waits_where_docker_publishes_the_daemon(tmp_path, published, origin):
    proc = _PowerShell(tmp_path).run(
        "function docker {\n"
        "    if ((@($args) -join ' ') -ne 'port pseudolife-mcp-daemon 8765/tcp') { throw 'another call' }\n"
        "    $global:LASTEXITCODE = [int](-not $env:PUBLISHED)\n"
        "    if ($env:PUBLISHED) { $env:PUBLISHED -split \"`n\" }\n}\n"
        "function Invoke-RestMethod($Uri, $TimeoutSec) {\n"
        "    if ($Uri -ne \"$env:ORIGIN/health\") { throw 'nothing answers' }\n"
        "    return [pscustomobject]@{ status = 'ok'; ready = $true }\n}\n"
        "function Start-Sleep { exit 3 }\n"
        "$ClientOnly = $false\n$composePlan = ''\n$composeEngine = 'rust'\n"
        + _wait("install-native.ps1") + "}\n",
        extra_env={"PUBLISHED": published, "ORIGIN": origin})
    assert proc.returncode == 0, _output(proc)
    assert f"STEP: Healthy: {origin}/health (Console: {origin}/ui/)" in _output(proc)
