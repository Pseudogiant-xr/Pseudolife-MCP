"""The native installers no longer start the retired Python daemon.

Maintainer rulings, 1 December 2026: a host whose Python daemon runs is
refused, naming pseudolife-mcp update to move it first (N12, option A); a host
whose Python daemon does not run, and a bank volume no daemon runs, are
refused too; each after preflight and before anything on the host changes,
with exit 1. A bank volume this installer labelled is its own unfinished
first install, which a rerun finishes. Each case runs the installers' own blocks with the native
helper, ``docker`` and the health probe stubbed, so no real host is asked
anything.
"""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

ROOT = Path(__file__).resolve().parents[1]
SH = "install-native.sh"
PS = "install-native.ps1"
RUNNING = ("This host's daemon is the retired Python daemon. Move it to the Rust daemon first with "
           "PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update (it backs up the bank, moves it and checks it; "
           "on Windows $env:PSEUDOLIFE_SHIM_ENGINE = 'native' first; a native client older than 0.26.0 runs "
           "pseudolife-mcp update --clients-only first), then rerun the installer. Nothing was changed.")
MOVE = ("move it to the Rust daemon with PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update (on Windows "
        "$env:PSEUDOLIFE_SHIM_ENGINE = 'native' first; a native client older than 0.26.0 runs "
        "pseudolife-mcp update --clients-only first), then rerun the installer.")
UNHEALTHY = ("This host's daemon is the retired Python daemon and it answers /health but does not report itself "
             "healthy, so pseudolife-mcp update cannot move it yet. Restore its health (docker logs "
             "pseudolife-mcp-daemon shows why), " + MOVE + " Nothing was changed.")
STOPPED = ("This host's daemon is the retired Python daemon and it is not running. Start it with its own compose "
           "file (or docker start pseudolife-mcp-daemon), " + MOVE + " Nothing was changed.")
BANK = "pseudolife-mcp-bank-pg18"


def bank_refusal(volume: str) -> str:
    return (f"This host holds a bank (volume {volume}) but no daemon runs it, and the installer cannot check or "
            "move a bank that no daemon runs. Start the daemon that last ran this bank with its own compose file; if it is the retired Python daemon, " + MOVE + " Nothing was changed.")


def _text(script: str) -> str:
    return (ROOT / "ops" / script).read_text(encoding="utf-8").replace("\r\n", "\n")


def _between(script: str, start: str, end: str, *, inclusive: bool = True) -> str:
    text = _text(script)
    assert text.count(start) == 1 and text.count(end) == 1, (script, start, end)
    a = text.index(start)
    b = text.index(end) + (len(end) if inclusive else 0)
    return text[a:b] + "\n"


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
needs_bash = pytest.mark.skipif(BASH is None, reason="needs a working bash")
needs_pwsh = pytest.mark.skipif(PWSH is None, reason="needs PowerShell 7")

PYTHON = Path(sys.executable).as_posix()
# What `installer json-field status` prints: a top-level string field, else "".
JSON_FIELD = ("'import json,sys; t=sys.stdin.read()\n"
              "try: v=json.loads(t)\nexcept ValueError: v=None\n"
              "s=v.get(\"status\") if isinstance(v,dict) else None\n"
              "print(s if isinstance(s,str) else \"\")'")
LABELLED = '{"org.pseudolife.created-by":"installer"}'
HEALTHY = '{"status": "ok", "version": "0.22.1", "auth": true}'


CONTAINER_SH = {
    "present": 'printf "/pseudolife-mcp-daemon\\n"',
    "absent": 'echo "Error: No such container: pseudolife-mcp-daemon" >&2; return 1',
    "error": 'echo "Cannot connect to the Docker daemon" >&2; return 1',
    "no socket": 'echo "dial unix /var/run/docker.sock: connect: no such file or directory" >&2; return 1',
}
CONTAINER_PS = {
    "present": "return '/pseudolife-mcp-daemon'",
    "absent": "$global:LASTEXITCODE = 1; return 'Error response from daemon: No such container: pseudolife-mcp-daemon'",
    "error": "$global:LASTEXITCODE = 1; return 'error during connect: the docker daemon is not running'",
    "no socket": "$global:LASTEXITCODE = 1; return 'dial unix /var/run/docker.sock: connect: no such file or directory'",
}


def _run_sh(tmp_path: Path, body: str, *, detect: str = "none", health: str | None = None,
            volumes: str = "", client_only: str = "", labels: str = "null",
            code: int = 200, container: str = "present", volume_ls_fails: bool = False) -> subprocess.CompletedProcess:
    calls = tmp_path / "calls"
    script = "\n".join([
        "set -euo pipefail",
        f"CALLS='{calls.as_posix()}'",
        f"CLIENT_ONLY='{client_only}'",
        "repo=/fixture/repo",
        "env_file=/fixture/repo/ops/.env",
        'step() { echo "==> $*"; }',
        'native_helper() { printf "helper|%s\\n" "$*" >>"$CALLS"; case "$1 ${2:-}" in '
        f'"engine detect") echo {detect} ;; "volume-names "*) printf "%s\\n" {BANK} pseudolife-mcp-state ;; '
        f'"json-field status") "{PYTHON}" -I -c {JSON_FIELD} ;; esac; }}',
        'docker() { printf "docker|%s\\n" "$*" >>"$CALLS"; case "$1 ${2:-}" in '
        f'"container inspect") {CONTAINER_SH[container]} ;; '
        + ('"volume ls") return 1 ;; ' if volume_ls_fails else f'"volume ls") printf "%s" "{volumes}" | tr "," "\\n" ;; ')
        + ''
        f'"volume inspect") printf "%s\\n" \'{labels}\' ;; esac; }}',
        ('curl() { printf "curl|%s\\n" "$*" >>"$CALLS"; return 7; }' if health is None else
         f"curl() {{ printf 'curl|%s\\n' \"$*\" >>\"$CALLS\"; "
         # The daemon here is asked directly, whatever proxy is set.
         "case \" $* \" in *' --noproxy * '*) ;; *) return 7 ;; esac; "
         f"case \" $* \" in *' -f'*) [ {code} -lt 400 ] || return 22 ;; esac; "
         # As a user's .curlrc with include would, unless -q comes first.
         f"[ \"$1\" = -q ] || printf 'HTTP/1.1 {code} X\r\n\r\n'; printf '%s' '{health}'; "
         f"case \" $* \" in *' -w '*) printf '\\n%s' {code} ;; esac; }}"),
        body,
        'echo "PASSED"',
    ])
    path = tmp_path / "run.sh"
    path.write_text(script, encoding="utf-8", newline="\n")
    return subprocess.run([BASH, path.as_posix()], capture_output=True, text=True, timeout=60,
                          stdin=subprocess.DEVNULL)


def _run_ps(tmp_path: Path, body: str, *, detect: str = "none", health: str | None = None,
            volumes: str = "", client_only: bool = False, labels: str = "null",
            code: int = 200, container: str = "present", volume_ls_fails: bool = False) -> subprocess.CompletedProcess:
    calls = tmp_path / "calls"
    health_fn = ("function Invoke-RestMethod { Add-Content -LiteralPath $env:CALLS -Value 'curl'; throw 'refused' }"
                 if health is None else
                 "function Invoke-RestMethod { Add-Content -LiteralPath $env:CALLS -Value 'curl'; "
                 "if ($args -notcontains '-NoProxy') { throw 'through the proxy' }; "
                 "if (\"$args\" -notlike '*-MaximumRedirection 0*') { throw 'follows a redirect' }; "
                 "$i = [array]::IndexOf($args, '-StatusCodeVariable'); "
                 f"if ($i -ge 0) {{ Set-Variable -Name $args[$i + 1] -Value {code} -Scope 1 }}; "
                 f"if ({code} -ge 400 -and $args -notcontains '-SkipHttpErrorCheck') {{ throw 'HTTP {code}' }}; "
                 f"return ('{health}' | ConvertFrom-Json) }}")
    vols = ", ".join(f"'{v}'" for v in volumes.split(",") if v) or ""
    script = "\n".join([
        "$ErrorActionPreference = 'Stop'",
        f"$ClientOnly = ${str(client_only).lower()}",
        "$repo = '/fixture/repo'",
        "$envFile = '/fixture/repo/ops/.env'",
        "function Step($msg) { Write-Output \"==> $msg\" }",
        "function Invoke-NativeHelper { Add-Content -LiteralPath $env:CALLS -Value ('helper|' + (@($args) -join ' '));"
        " $global:LASTEXITCODE = 0;"
        f" if ($args[0] -eq 'engine') {{ return '{detect}' }};"
        f" if ($args[0] -eq 'volume-names') {{ return @('{BANK}', 'pseudolife-mcp-state') }} }}",
        "function docker { Add-Content -LiteralPath $env:CALLS -Value ('docker|' + (@($args) -join ' '));"
        f" $global:LASTEXITCODE = 0; if ($args[0] -eq 'container') {{ {CONTAINER_PS[container]} }};"
        f" if ($args[1] -eq 'inspect') {{ return '{labels}' }};"
        + (" $global:LASTEXITCODE = 1; return @() }" if volume_ls_fails else f" return @({vols}) }}"),
        health_fn,
        body,
        "Write-Output 'PASSED'",
    ])
    path = tmp_path / "run.ps1"
    path.write_text(script, encoding="utf-8")
    return subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", str(path)], capture_output=True,
                          text=True, timeout=120, env={**os.environ, "CALLS": str(calls)}, stdin=subprocess.DEVNULL)


def _calls(tmp_path: Path) -> list[str]:
    log = tmp_path / "calls"
    return log.read_text(encoding="utf-8").splitlines() if log.exists() else []


RETIRED_SH = ("# >>> retired daemon >>>", "# <<< retired daemon <<<")
RETIRED_PS = RETIRED_SH


# -- the retired daemon block -------------------------------------------------------

def _retired(shell: str, tmp_path: Path, **kwargs) -> subprocess.CompletedProcess:
    if shell == "bash":
        if BASH is None:
            pytest.skip("needs a working bash")
        return _run_sh(tmp_path, _between(SH, *RETIRED_SH), **kwargs)
    if PWSH is None:
        pytest.skip("needs PowerShell 7")
    return _run_ps(tmp_path, _between(PS, *RETIRED_PS), **kwargs)


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("health", [HEALTHY, '{"version":"0.22.1","status":"ok"}', '{"status": "ok"}'],
                         ids=["ok", "compact", "no-version"])
def test_a_running_python_daemon_is_refused_naming_the_update_that_moves_it(tmp_path, shell, health):
    result = _retired(shell, tmp_path, detect="python", health=health, volumes=BANK)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED" not in result.stdout
    assert result.stderr.strip().splitlines() == [RUNNING]
    assert not [c for c in _calls(tmp_path) if c.startswith("docker|") and "container inspect" not in c]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("health", [None], ids=["no-answer"])
def test_a_python_daemon_that_does_not_run_is_refused_before_anything_changes(tmp_path, shell, health):
    # With no /health answer the daemon is not running: it has to be started
    # before update can move it.
    result = _retired(shell, tmp_path, detect="python", health=health, volumes=BANK)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED" not in result.stdout
    assert result.stderr.strip().splitlines() == [STOPPED]
    assert not [c for c in _calls(tmp_path) if c.startswith("docker|") and "volume ls" not in c and "container inspect" not in c]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("health, code", [
    ('{"status": "degraded", "version": "0.22.1"}', 503),   # what the Python daemon sends when degraded
    ('{"status": "error"}', 500),
    ('{"status": "degraded", "version": "0.22.1"}', 200),
    ('{"status": "OK", "version": "0.22.1"}', 200),           # update compares case-sensitively
    ('"starting"', 200),
    ('{"status": "ok", "version": "0.22.1"}', 503),           # update requires a 2xx answer
    ('{"status": "degraded", "version": "0.22.1", "db": {"status": "ok"}}', 200),  # only the top-level status counts
    ('{"status": ["ok"], "version": "0.22.1"}', 200),        # a status that is not a string
], ids=["degraded-503", "error-500", "degraded-200", "upper-ok", "not-an-object", "ok-body-503", "nested-ok", "status-not-a-string"])
def test_a_python_daemon_that_answers_unhealthy_is_told_to_restore_it_first(tmp_path, shell, health, code):
    # pseudolife-mcp update moves a Python daemon only once /health reports
    # status ok, so any other answer, a 503 included, is neither "not
    # running" nor ready to move.
    result = _retired(shell, tmp_path, detect="python", health=health, volumes=BANK, code=code)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED" not in result.stdout
    assert result.stderr.strip().splitlines() == [UNHEALTHY]
    assert not [c for c in _calls(tmp_path) if c.startswith("docker|") and "container inspect" not in c]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_a_bank_no_daemon_runs_is_refused_before_anything_changes(tmp_path, shell):
    result = _retired(shell, tmp_path, detect="none", volumes=f"other-volume,{BANK}")
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED" not in result.stdout
    assert result.stderr.strip().splitlines() == [bank_refusal(BANK)]
    assert [c for c in _calls(tmp_path) if c.startswith("docker|") and "container inspect" not in c] == [
        "docker|volume ls --format {{.Name}}", "docker|volume inspect --format {{json .Labels}} " + BANK]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("labels, refused", [
    ('{"org.pseudolife.created-by":"installer"}', False),   # this installer's unfinished first install
    ('{"org.pseudolife.created-by":"installer","other":"x"}', False),
    ('{"org.pseudolife.created-by":"someone-else"}', True),
    ('{"org.pseudolife.created-by-x":"installer"}', True),
    ("{}", True),
])
def test_a_bank_the_installer_made_is_an_unfinished_install_not_a_python_bank(tmp_path, shell, labels, refused):
    # Stage 4c labels the volumes it creates: a first install that stopped
    # before its daemon ran is finished by a rerun, not refused.
    result = _retired(shell, tmp_path, detect="none", volumes=BANK, labels=labels)
    if refused:
        assert result.returncode == 1, result.stdout + result.stderr
        assert result.stderr.strip().splitlines() == [bank_refusal(BANK)]
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert "PASSED" in result.stdout and result.stderr == ""


@pytest.mark.parametrize("script", [SH, PS])
def test_the_installer_labels_the_volumes_it_creates(script):
    block = _between(script, "# >>> create volumes >>>", "# <<< create volumes <<<")
    assert "docker volume create --label org.pseudolife.created-by=installer " in block


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("detect, volumes", [
    ("none", ""),                                   # a new install: Rust
    ("none", f"{BANK}-old,x{BANK}"),                # names that only look like the bank
    ("rust", BANK),                                 # an accepted Rust daemon, stopped or running
    ("rust-unaccepted", BANK),
    ("rust-checkout", BANK),
])
def test_every_other_host_passes_the_block(tmp_path, shell, detect, volumes):
    result = _retired(shell, tmp_path, detect=detect, volumes=volumes)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASSED" in result.stdout
    assert result.stderr == ""
    assert not [c for c in _calls(tmp_path) if c.startswith("curl")]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_a_client_only_install_asks_nothing(tmp_path, shell):
    result = _retired(shell, tmp_path, detect="python", volumes=BANK,
                      client_only="1" if shell == "bash" else True)
    assert result.returncode == 0, result.stdout + result.stderr
    assert _calls(tmp_path) == []


@pytest.mark.parametrize("script, preflight, first_change", [
    (SH, '"$repo/ops/preflight-native.sh"', "# ── 3c. ops/.env line endings"),
    (PS, '& (Join-Path $PSScriptRoot "preflight-native.ps1")', "# -- 4c. create volumes"),
])
def test_the_check_follows_preflight_and_precedes_every_host_change(script, preflight, first_change):
    text = _text(script)
    block = text.index(RETIRED_SH[0])
    assert text.index(preflight) < block < text.index(first_change)
    # Nothing before it, past the client-only branch, marks the host changed.
    marks = ("NATIVE_HOST_CHANGING=1" if script == SH else "$script:nativeHostChanging = $true")
    late_stage = text.index("# >>> native client late stage >>>")
    preflight_end = text.index(preflight)
    between = text[preflight_end:block]
    assert marks not in between, script
    assert text.index("# >>> volumes >>>") > block and text.index("# >>> managed configuration >>>") > block
    assert late_stage < block


# -- the daemon engine stage ----------------------------------------------------------

@needs_bash
@pytest.mark.parametrize("installed, bank, expected", [
    ("none", "1", None), ("none", "", "rust"), ("python", "1", "python"), ("rust", "1", "rust"),
    ("none", "labelled", "rust"),   # this installer's unfinished first install
])
def test_sh_the_engine_stage_refuses_a_bank_without_a_daemon(tmp_path, installed, bank, expected):
    stage = _between(SH, "# ── 4b. daemon engine", "# ── 4c. create volumes", inclusive=False)
    stage = stage.replace(next(line for line in stage.splitlines() if line.startswith("engine_helper()")), "")
    body = "\n".join([
        _between(SH, *RETIRED_SH).split("if [ -z \"$CLIENT_ONLY\" ]", 1)[0],
        'engine_helper() { case "$1" in detect) echo ' + installed + ' ;; prepare) [ "$5" = python ] || echo /f/e.yml ;; esac; }',
        f"ENGINE=''\nRUST_BEARER=1\nTRANSPORT=shim\nPSEUDOLIFE_MCP_TOKEN=fixture\nBANK_EXISTED='{'1' if bank else ''}'\nbank_vol={BANK}",
        f"env_file='{(tmp_path / 'absent.env').as_posix()}'",
        "get_env() { :; }",
        stage,
        'echo "RESULT:$COMPOSE_ENGINE"',
    ])
    result = _run_sh(tmp_path, body, labels=LABELLED if bank == "labelled" else "null")
    if expected in (None, "python"):
        assert result.returncode == 1, result.stdout + result.stderr
        assert result.stderr.strip().splitlines() == [bank_refusal(BANK) if expected is None else RUNNING]
        assert "RESULT:" not in result.stdout
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert f"RESULT:{expected}" in result.stdout


@needs_pwsh
@pytest.mark.parametrize("installed, bank, expected", [
    ("none", True, None), ("none", False, "rust"), ("python", True, "python"), ("rust", True, "rust"),
    ("none", "labelled", "rust"),   # this installer's unfinished first install
])
def test_ps_the_engine_stage_refuses_a_bank_without_a_daemon(tmp_path, installed, bank, expected):
    stage = _between(PS, "# -- 4b. daemon engine", "# -- 4c. create volumes", inclusive=False)
    definition = stage[stage.index("function Invoke-EngineHelper"):stage.index("$installedEngine =")]
    retired = _between(PS, *RETIRED_PS)
    body = "\n".join([
        retired[:retired.index("if (-not $ClientOnly)")],
        "function Invoke-EngineHelper { $global:LASTEXITCODE = 0;"
        f" if ($args[0] -eq 'detect') {{ return '{installed}' }}; if ($args[4] -ne 'python') {{ return '/f/e.yml' }} }}",
        "$Engine = ''\n$rustBearer = $true\n$Transport = 'shim'\n$env:PSEUDOLIFE_MCP_TOKEN = 'fixture'",
        f"$envFile = '{tmp_path / 'absent.env'}'",
        f"$bankExisted = ${'true' if bank else 'false'}\n$bankVol = '{BANK}'",
        "function Get-EnvValue($name) { return $null }",
        stage.replace(definition, ""),
        'Write-Output "RESULT:$composeEngine"',
    ])
    result = _run_ps(tmp_path, body, labels=LABELLED if bank == "labelled" else "null")
    if expected in (None, "python"):
        assert result.returncode == 1, result.stdout + result.stderr
        assert result.stderr.strip().splitlines() == [bank_refusal(BANK) if expected is None else RUNNING]
        assert "RESULT:" not in result.stdout
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert f"RESULT:{expected}" in result.stdout


# -- stage 7 and the success record ----------------------------------------------

@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("case", ["running", "stopped", "bank"])
def test_a_refusal_after_the_download_says_the_download_is_kept(tmp_path, shell, case):
    # Preflight staged the verified client before this block: like every
    # other refusal after that, it says the download stays for a rerun (the
    # running text too, maintainer ruling 1 December 2026).
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / "SHA256SUMS").write_text("x\n", encoding="utf-8")
    kwargs = {"running": {"detect": "python", "health": HEALTHY, "volumes": BANK},
              "stopped": {"detect": "python"},
              "bank": {"detect": "none", "volumes": BANK}}[case]
    if shell == "bash":
        if BASH is None:
            pytest.skip("needs a working bash")
        body = f"native_dir='{downloads.as_posix()}'\n" + _between(SH, *RETIRED_SH)
        result = _run_sh(tmp_path, body, **kwargs)
    else:
        if PWSH is None:
            pytest.skip("needs PowerShell 7")
        body = f"$script:nativeDownloads = '{downloads}'\n" + _between(PS, *RETIRED_PS)
        result = _run_ps(tmp_path, body, **kwargs)
    assert result.returncode == 1, result.stdout + result.stderr
    [line] = result.stderr.strip().splitlines()
    expected = {"running": RUNNING, "stopped": STOPPED, "bank": bank_refusal(BANK)}[case]
    shown = downloads.as_posix() if shell == "bash" else str(downloads)
    assert line == expected.replace(
        "Nothing was changed.",
        f"Nothing else was changed: the download in {shown} is kept for a rerun (delete it to free the space)."), line


@pytest.mark.parametrize("script", [SH, PS])
def test_no_installer_path_keeps_or_switches_a_python_daemon(script):
    # The straight-to-switch path of the first N12 ruling is gone (option A):
    # no stage keeps a Python daemon, and no step switches engines.
    text = _text(script)
    for gone in ("# >>> engine switch >>>", "# >>> keep the retired daemon >>>", "SWITCH_ENGINE", "switchEngine",
                 "update --engine", "'--engine', $switch"):
        assert gone not in text, gone


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("recorded", [True, False], ids=["recorded", "unrecorded"])
def test_a_labelled_bank_with_a_recorded_deployment_is_refused(tmp_path, shell, recorded):
    # The label outlives the first run: once ops/.env records a finished
    # install (its last step), the bank is no longer the installer's own
    # unfinished one, and is refused.
    env = tmp_path / "repo" / "ops" / ".env"
    env.parent.mkdir(parents=True)
    env.write_text("PSEUDOLIFE_INSTALL_IMAGES_HASH=abc123\n" if recorded else "PSEUDOLIFE_INSTALL_EXTRACTOR=sidecar\n",
                   encoding="utf-8")
    labels = '{"org.pseudolife.created-by":"installer"}'
    if shell == "bash":
        if BASH is None:
            pytest.skip("needs a working bash")
        body = f"env_file='{env.as_posix()}'\n" + _between(SH, *RETIRED_SH)
        result = _run_sh(tmp_path, body, detect="none", volumes=BANK, labels=labels)
    else:
        if PWSH is None:
            pytest.skip("needs PowerShell 7")
        body = f"$envFile = '{env}'\n" + _between(PS, *RETIRED_PS)
        result = _run_ps(tmp_path, body, detect="none", volumes=BANK, labels=labels)
    if recorded:
        assert result.returncode == 1, result.stdout + result.stderr
        assert result.stderr.strip().splitlines() == [bank_refusal(BANK)]
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert "PASSED" in result.stdout


# -- a Python record with no container (the conductor's review, 1 December 2026) --

@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_a_python_record_with_no_container_and_no_bank_installs_as_a_fresh_host(tmp_path, shell):
    # docker compose down, or a removed container, leaves only the record:
    # there is no daemon to start or move, so no "docker start" for a
    # container that does not exist.
    flag = 'echo "STALE:$RETIRED_STALE_PYTHON"' if shell == "bash" else 'Write-Output "STALE:$script:retiredStalePython"'
    if shell == "bash":
        if BASH is None:
            pytest.skip("needs a working bash")
        result = _run_sh(tmp_path, _between(SH, *RETIRED_SH) + flag, detect="python", container="absent")
    else:
        if PWSH is None:
            pytest.skip("needs PowerShell 7")
        result = _run_ps(tmp_path, _between(PS, *RETIRED_PS) + flag, detect="python", container="absent")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "STALE:1" in result.stdout or "STALE:True" in result.stdout, result.stdout
    assert "PASSED" in result.stdout
    assert result.stderr.strip() == ""
    assert not [c for c in _calls(tmp_path) if c.startswith("curl")]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("labels, refused", [("null", True), (LABELLED, False)], ids=["bank", "own-unfinished-bank"])
def test_a_python_record_with_no_container_and_a_bank_gets_the_bank_refusal(tmp_path, shell, labels, refused):
    result = _retired(shell, tmp_path, detect="python", container="absent", volumes=BANK, labels=labels)
    if refused:
        assert result.returncode == 1, result.stdout + result.stderr
        assert result.stderr.strip().splitlines() == [bank_refusal(BANK)]
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert "PASSED" in result.stdout
    assert not [c for c in _calls(tmp_path) if c.startswith("curl")]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_a_stopped_python_container_that_exists_still_gets_the_stopped_text(tmp_path, shell):
    # The near miss: the container is there but does not answer.
    result = _retired(shell, tmp_path, detect="python", container="present", volumes=BANK)
    assert result.returncode == 1, result.stdout + result.stderr
    assert result.stderr.strip().splitlines() == [STOPPED]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("container", ["error", "no socket"])
def test_a_container_docker_cannot_inspect_is_refused_not_taken_for_absent(tmp_path, shell, container):
    result = _retired(shell, tmp_path, detect="python", container=container, volumes=BANK)
    assert result.returncode == 1, result.stdout + result.stderr
    assert result.stderr.strip().splitlines() == [
        "Cannot inspect the existing daemon container; check docker info and rerun. Nothing was started."]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("detect", ["none", "python"])
def test_a_volume_list_docker_cannot_give_is_refused_not_taken_for_no_bank(tmp_path, shell, detect):
    # Fail closed, in both installers: an unreadable list is not an empty one.
    result = _retired(shell, tmp_path, detect=detect, container="absent", volumes=BANK, volume_ls_fails=True)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "Could not list Docker volumes; check docker info and rerun." in result.stderr
    assert "PASSED" not in result.stdout


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_a_volume_named_in_another_case_is_not_the_bank(tmp_path, shell):
    # Docker volume names are case-sensitive: sh's grep -Fx and PowerShell's
    # -ccontains agree.
    result = _retired(shell, tmp_path, detect="none", volumes=BANK.upper())
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASSED" in result.stdout


@needs_bash
def test_sh_the_engine_stage_takes_a_stale_python_record_for_no_daemon(tmp_path):
    stage = _between(SH, "# ── 4b. daemon engine", "# ── 4c. create volumes", inclusive=False)
    stage = stage.replace(next(line for line in stage.splitlines() if line.startswith("engine_helper()")), "")
    body = "\n".join([
        _between(SH, *RETIRED_SH).split("if [ -z \"$CLIENT_ONLY\" ]", 1)[0],
        'engine_helper() { case "$1" in detect) echo python ;; prepare) echo /f/e.yml ;; esac; }',
        f"ENGINE=''\nRUST_BEARER=1\nTRANSPORT=shim\nPSEUDOLIFE_MCP_TOKEN=fixture\nBANK_EXISTED=''\nbank_vol={BANK}",
        f"env_file='{(tmp_path / 'absent.env').as_posix()}'",
        "RETIRED_STALE_PYTHON=1",
        "get_env() { :; }",
        stage,
        'echo "RESULT:$COMPOSE_ENGINE:$INSTALLED_ENGINE"',
    ])
    result = _run_sh(tmp_path, body)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "RESULT:rust:none" in result.stdout


@needs_pwsh
def test_ps_the_engine_stage_takes_a_stale_python_record_for_no_daemon(tmp_path):
    stage = _between(PS, "# -- 4b. daemon engine", "# -- 4c. create volumes", inclusive=False)
    definition = stage[stage.index("function Invoke-EngineHelper"):stage.index("$installedEngine =")]
    retired = _between(PS, *RETIRED_PS)
    body = "\n".join([
        retired[:retired.index("$script:retiredStalePython = $false")],
        "function Invoke-EngineHelper { $global:LASTEXITCODE = 0;"
        " if ($args[0] -eq 'detect') { return 'python' }; return '/f/e.yml' }",
        "$Engine = ''\n$rustBearer = $true\n$Transport = 'shim'\n$env:PSEUDOLIFE_MCP_TOKEN = 'fixture'",
        f"$envFile = '{tmp_path / 'absent.env'}'",
        f"$bankExisted = $false\n$bankVol = '{BANK}'",
        "$script:retiredStalePython = $true",
        "function Get-EnvValue($name) { return $null }",
        stage.replace(definition, ""),
        'Write-Output "RESULT:${composeEngine}:$installedEngine"',
    ])
    result = _run_ps(tmp_path, body)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "RESULT:rust:none" in result.stdout


@pytest.mark.skipif(os.name == "nt", reason="the docker stand-in the native client runs is a shell script")
@pytest.mark.parametrize("record", ["release-record", "checkout-record"])
def test_the_real_client_reads_a_stale_python_record_and_the_installs_rust_record_supersedes_it(tmp_path, record):
    # No stubbed detect: the native client's own engine detect, with no
    # daemon container, answers python from a leftover record, the retired
    # daemon block takes that for a host with no daemon, and the release
    # record a successful install's engine accept writes makes detect answer
    # rust afterwards, whichever record was left.
    from tests.native_helper_standin import require_native_binary
    import json
    binary = require_native_binary()
    data = tmp_path / "data"
    (data / "update-engine").mkdir(parents=True)
    repo = tmp_path / "repo"
    (repo / "data" / "update-engine").mkdir(parents=True)
    release = data / "update-engine" / "docker-compose.release-accepted.json"
    python_accepted = repo / "data" / "update-engine" / "docker-compose.python-accepted.json"
    if record == "release-record":
        release.write_text(json.dumps({"services": {"pseudolife-daemon": {
            "labels": {"org.pseudolife.engine": "python", "org.pseudolife.release": "0.22.1"}}}}))
    else:
        python_accepted.write_text("{}")
    env_file = tmp_path / "ops.env"
    env_file.write_text("")
    docker = tmp_path / "docker-standin"
    docker.write_text('#!/bin/sh\necho "Error: No such object: pseudolife-mcp-daemon" >&2\nexit 1\n')
    docker.chmod(0o755)
    env = {**os.environ, "PSEUDOLIFE_MCP_DATA_DIR": str(data), "PSEUDOLIFE_DOCKER": str(docker), "HOME": str(tmp_path)}

    def detect() -> str:
        ran = subprocess.run([str(binary), "installer", "engine", "detect", "--repo", str(repo)], capture_output=True,
                             text=True, timeout=60, env=env, stdin=subprocess.DEVNULL)
        assert ran.returncode == 0, ran.stderr
        return ran.stdout.strip()

    assert detect() == "python"
    # The real engine detect; volume-names (which reads ops/.env through
    # docker compose) stays the fixture's.
    body = (f"native_helper() {{ case \"$1\" in engine) PSEUDOLIFE_MCP_DATA_DIR='{data}' PSEUDOLIFE_DOCKER='{docker}' "
            f"'{binary}' installer \"$@\" ;; volume-names) printf '%s\\n' {BANK} pseudolife-mcp-state ;; esac; }}\n"
            f"repo='{repo}'\nenv_file='{env_file}'\n" + _between(SH, *RETIRED_SH) + 'echo "STALE:$RETIRED_STALE_PYTHON"')
    result = _run_sh(tmp_path, body, container="absent")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "STALE:1" in result.stdout and "PASSED" in result.stdout
    # What engine accept writes at the end of the install (write_overlay).
    os.utime(python_accepted if python_accepted.exists() else release, (1_000_000_000, 1_000_000_000))
    release.write_text(json.dumps({"services": {"pseudolife-daemon": {
        "image": "ghcr.io/example/pseudolife-daemon-rust:0.28.0",
        "labels": {"org.pseudolife.engine": "rust", "org.pseudolife.release": "0.28.0",
                   "org.pseudolife.activation": "1"}}}}))
    assert detect() == "rust"
