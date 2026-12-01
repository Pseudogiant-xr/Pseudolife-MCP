"""The native installers no longer start the retired Python daemon.

Maintainer ruling, 1 December 2026: a host whose Python daemon runs (it
answers /health with status ok and its version, which the engine switch
after the install reads) keeps it as it is and is moved to the Rust daemon
by that switch; a host whose Python daemon does not run, and a bank volume no
daemon runs, are refused (exit 1) after preflight and before anything on the
host changes. Each case runs the installers' own blocks with the native
helper, ``docker`` and the health probe stubbed, so no real host is asked
anything.
"""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess

import pytest

ROOT = Path(__file__).resolve().parents[1]
SH = "install-native.sh"
PS = "install-native.ps1"
STOPPED = ("This host's daemon is the retired Python daemon and it is not running, so the installer cannot move it "
           "to the Rust daemon. Start it with its own compose file (or docker start pseudolife-mcp-daemon), then "
           "rerun the installer. Nothing was changed.")
BANK = "pseudolife-mcp-bank-pg18"


def bank_refusal(volume: str) -> str:
    return (f"This host holds a bank (volume {volume}) but no daemon runs it, and the installer can no longer start "
            "the retired Python daemon that checks and moves an existing bank. Start the daemon that last ran this "
            "bank with its own compose file, then rerun the installer (or pseudolife-mcp update) to move it to the "
            "Rust daemon. Nothing was changed.")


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

HEALTHY = '{"status": "ok", "version": "0.22.1", "auth": true}'


def _run_sh(tmp_path: Path, body: str, *, detect: str = "none", health: str | None = None,
            volumes: str = "", client_only: str = "", labels: str = "null") -> subprocess.CompletedProcess:
    calls = tmp_path / "calls"
    script = "\n".join([
        "set -euo pipefail",
        f"CALLS='{calls.as_posix()}'",
        f"CLIENT_ONLY='{client_only}'",
        "repo=/fixture/repo",
        "env_file=/fixture/repo/ops/.env",
        'step() { echo "==> $*"; }',
        'native_helper() { printf "helper|%s\\n" "$*" >>"$CALLS"; case "$1 ${2:-}" in '
        f'"engine detect") echo {detect} ;; "volume-names "*) printf "%s\\n" {BANK} pseudolife-mcp-state ;; esac; }}',
        'docker() { printf "docker|%s\\n" "$*" >>"$CALLS"; case "$1 ${2:-}" in '
        f'"volume ls") printf "%s" "{volumes}" | tr "," "\\n" ;; '
        f'"volume inspect") printf "%s\\n" \'{labels}\' ;; esac; }}',
        ('curl() { printf "curl|%s\\n" "$*" >>"$CALLS"; return 7; }' if health is None else
         f"curl() {{ printf 'curl|%s\\n' \"$*\" >>\"$CALLS\"; printf '%s' '{health}'; }}"),
        body,
        'echo "PASSED"',
    ])
    path = tmp_path / "run.sh"
    path.write_text(script, encoding="utf-8", newline="\n")
    return subprocess.run([BASH, path.as_posix()], capture_output=True, text=True, timeout=60,
                          stdin=subprocess.DEVNULL)


def _run_ps(tmp_path: Path, body: str, *, detect: str = "none", health: str | None = None,
            volumes: str = "", client_only: bool = False, labels: str = "null") -> subprocess.CompletedProcess:
    calls = tmp_path / "calls"
    health_fn = ("function Invoke-RestMethod { Add-Content -LiteralPath $env:CALLS -Value 'curl'; throw 'refused' }"
                 if health is None else
                 "function Invoke-RestMethod { Add-Content -LiteralPath $env:CALLS -Value 'curl'; "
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
        f" $global:LASTEXITCODE = 0; if ($args[1] -eq 'inspect') {{ return '{labels}' }}; return @({vols}) }}",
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
def test_a_running_python_daemon_is_kept_for_the_switch(tmp_path, shell):
    result = _retired(shell, tmp_path, detect="python", health=HEALTHY, volumes=BANK)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "PASSED" in result.stdout
    assert result.stderr == ""


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("health", [None, '{"status": "starting", "version": "0.22.1"}', '{"status": "ok"}',
                                    '{"status": "ok", "version": ""}'],
                         ids=["no-answer", "not-ok", "no-version", "empty-version"])
def test_a_python_daemon_that_does_not_run_is_refused_before_anything_changes(tmp_path, shell, health):
    # The engine switch reads the running daemon's /health version: without
    # an ok answer that names it, the move cannot run, so nothing starts.
    result = _retired(shell, tmp_path, detect="python", health=health, volumes=BANK)
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED" not in result.stdout
    assert result.stderr.strip().splitlines() == [STOPPED]
    assert not [c for c in _calls(tmp_path) if c.startswith("docker|") and "volume ls" not in c]


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_a_bank_no_daemon_runs_is_refused_before_anything_changes(tmp_path, shell):
    result = _retired(shell, tmp_path, detect="none", volumes=f"other-volume,{BANK}")
    assert result.returncode == 1, result.stdout + result.stderr
    assert "PASSED" not in result.stdout
    assert result.stderr.strip().splitlines() == [bank_refusal(BANK)]
    assert [c for c in _calls(tmp_path) if c.startswith("docker|")] == [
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
    ("none", "1", None), ("none", "", "rust|"), ("python", "1", "python|rust"), ("rust", "1", "rust|"),
])
def test_sh_the_engine_stage_refuses_a_bank_without_a_daemon(tmp_path, installed, bank, expected):
    stage = _between(SH, "# ── 4b. daemon engine", "# ── 4c. create volumes", inclusive=False)
    stage = stage.replace(next(line for line in stage.splitlines() if line.startswith("engine_helper()")), "")
    body = "\n".join([
        _between(SH, *RETIRED_SH).split("if [ -z \"$CLIENT_ONLY\" ]", 1)[0],
        'engine_helper() { case "$1" in detect) echo ' + installed + ' ;; prepare) [ "$5" = python ] || echo /f/e.yml ;; esac; }',
        f"ENGINE=''\nRUST_BEARER=1\nTRANSPORT=shim\nPSEUDOLIFE_MCP_TOKEN=fixture\nBANK_EXISTED='{bank}'\nbank_vol={BANK}",
        "get_env() { :; }",
        stage,
        'echo "RESULT:$COMPOSE_ENGINE|$SWITCH_ENGINE"',
    ])
    result = _run_sh(tmp_path, body)
    if expected is None:
        assert result.returncode == 1, result.stdout + result.stderr
        assert result.stderr.strip().splitlines() == [bank_refusal(BANK)]
        assert "RESULT:" not in result.stdout
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert f"RESULT:{expected}" in result.stdout


@needs_pwsh
@pytest.mark.parametrize("installed, bank, expected", [
    ("none", True, None), ("none", False, "rust|"), ("python", True, "python|rust"), ("rust", True, "rust|"),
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
        f"$bankExisted = ${str(bank).lower()}\n$bankVol = '{BANK}'",
        "function Get-EnvValue($name) { return $null }",
        stage.replace(definition, ""),
        'Write-Output "RESULT:$composeEngine|$switchEngine"',
    ])
    result = _run_ps(tmp_path, body)
    if expected is None:
        assert result.returncode == 1, result.stdout + result.stderr
        assert result.stderr.strip().splitlines() == [bank_refusal(BANK)]
        assert "RESULT:" not in result.stdout
    else:
        assert result.returncode == 0, result.stdout + result.stderr
        assert f"RESULT:{expected}" in result.stdout


# -- stage 7 and the success record ----------------------------------------------

@needs_bash
@pytest.mark.parametrize("engine", ["python", "rust"])
def test_sh_a_kept_python_daemon_is_neither_recreated_nor_recorded(tmp_path, engine):
    stage7 = _between(SH, "# ── 7. bring the stack up", "# ── 8b. Claude Code plugin", inclusive=False)
    record = _between(SH, "# >>> record successful deployment >>>", "# <<< record successful deployment <<<")
    body = "\n".join([
        f"COMPOSE_ENGINE={engine}\nengine_files=()\ncompose_file=/f/c.yml\noverride_file=/f/o.yml",
        "NATIVE_HOST_CHANGING=''",
        # It reads what is piped to it, as the real step does (else the
        # writer can die of SIGPIPE under pipefail).
        'installer_state() { [ -t 0 ] || cat >/dev/null; printf "state|%s\\n" "$1" >>"$CALLS"; echo "{}"; }',
        'native_helper() { case "$1" in json-field) echo unchanged ;; esac; }',
        stage7,
        record,
        'echo "PLAN=$compose_plan"',
    ])
    result = _run_sh(tmp_path, body)
    assert result.returncode == 0, result.stdout + result.stderr
    calls = _calls(tmp_path)
    if engine == "python":
        assert ("==> Daemon left as it is: the retired Python daemon runs until the switch to the Rust daemon "
                "after the install.") in result.stdout.splitlines()
        assert calls == [], calls
        assert "PLAN=unchanged" in result.stdout
    else:
        assert "Daemon left as it is" not in result.stdout
        assert calls == ["state|plan", "state|started", "state|record"], calls


@needs_pwsh
@pytest.mark.parametrize("engine", ["python", "rust"])
def test_ps_a_kept_python_daemon_is_neither_recreated_nor_recorded(tmp_path, engine):
    stage7 = _between(PS, "# -- 7. bring the stack up", "# -- 8b. Claude Code plugin", inclusive=False)
    record = _between(PS, "# >>> record successful deployment >>>", "# <<< record successful deployment <<<")
    body = "\n".join([
        f"$composeEngine = '{engine}'\n$engineFiles = @()\n$composeFile = '/f/c.yml'\n$overrideFile = '/f/o.yml'",
        "$resolvedInstructionChoices = @{}\n$resolvedGenericTarget = $null",
        "function Invoke-InstallerState { Add-Content -LiteralPath $env:CALLS -Value ('state|' + $args[0]);"
        " return '{\"action\": \"unchanged\"}' }",
        stage7,
        record,
        'Write-Output "PLAN=$composePlan"',
    ])
    result = _run_ps(tmp_path, body)
    assert result.returncode == 0, result.stdout + result.stderr
    calls = _calls(tmp_path)
    if engine == "python":
        assert ("==> Daemon left as it is: the retired Python daemon runs until the switch to the Rust daemon "
                "after the install.") in result.stdout.splitlines()
        assert calls == [], calls
        assert "PLAN=unchanged" in result.stdout
    else:
        assert "Daemon left as it is" not in result.stdout
        assert calls == ["state|plan", "state|started", "state|record"], calls


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("case", ["stopped", "bank"])
def test_a_refusal_after_the_download_says_the_download_is_kept(tmp_path, shell, case):
    # Preflight staged the verified client before this block: like every
    # other refusal after that, it says the download stays for a rerun.
    downloads = tmp_path / "downloads"
    downloads.mkdir()
    (downloads / "SHA256SUMS").write_text("x\n", encoding="utf-8")
    kwargs = {"detect": "python"} if case == "stopped" else {"detect": "none", "volumes": BANK}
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
    expected = STOPPED if case == "stopped" else bank_refusal(BANK)
    shown = downloads.as_posix() if shell == "bash" else str(downloads)
    assert line == expected.replace(
        "Nothing was changed.",
        f"Nothing else was changed: the download in {shown} is kept for a rerun (delete it to free the space)."), line
