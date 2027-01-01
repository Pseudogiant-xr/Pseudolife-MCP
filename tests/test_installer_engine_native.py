"""Docker-tier engine selection in the native installers (ops/install-native.*).

The daemon engine stage (4b), the bearer refusals of stages 4b and 5b, the
engine record after health and stage 7's engine overlays. The retired Python
daemon's own block (a Python daemon, running or stopped, and a bank no daemon
runs, all refused) is tests/test_installer_retired_daemon.py's. Each stage runs sliced, with the
engine step stubbed or (where a test says so) answered by the built native
client against a fixture docker; the native step itself is tested in
rust/shim (engine.rs, tests/cli_installer_contract.rs).
"""
import json
import os
import subprocess
import sys

import pytest

from rust.ci import release_version
from tests.installer_fragments import ROOT, _bash_variants
from tests.native_helper_standin import require_native_binary
from tests.test_installer_client_only_native import _Shell, _block
from tests.test_installer_client_only_ps_native import _PowerShell, _output

# The daemon container's labels (rust/shim/src/cli/update/engine.rs).
ENGINE_LABEL = "org.pseudolife.engine"
ACTIVATION_LABEL = "org.pseudolife.activation"
RELEASE_LABEL = "org.pseudolife.release"
CHECKOUT_LABEL = "org.pseudolife.checkout"
RUNNING = ("This host's daemon is the retired Python daemon. Move it to the Rust daemon first with "
           "PSEUDOLIFE_SHIM_ENGINE=native pseudolife-mcp update (it backs up the bank, moves it and checks it; "
           "on Windows $env:PSEUDOLIFE_SHIM_ENGINE = 'native' first; a native client older than 0.26.0 runs "
           "pseudolife-mcp update --clients-only first), then rerun the installer. Nothing was changed.")


# A bank volume with no daemon (installed none) is refused before the bearer
# check: test_installer_retired_daemon.py's engine stage tests.
@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("flag,installed,bank", [("", "none", False), ("", "rust-unaccepted", False),
                                                 ("rust", "none", False), ("", "rust", False)],
                         ids=["default", "unfinished-rust", "explicit-rust", "rust-installed"])
@pytest.mark.parametrize("transport", ["shim", "http"], ids=["no-token", "http-without-token"])
def test_a_bearer_the_install_cannot_mint_is_decided_before_anything_is_pulled(tmp_path, script, flag,
                                                                               installed, bank, transport):
    # Conductor round-4 delta: an install that will have no bearer token
    # (--no-token, or the http transport with none set: the engine flag block
    # leaves the bearer flag empty for both) gets none from stage 5b. Stage 4b
    # knows that before its prepare pulls the image and fills the models
    # volume. The Python daemon is retired (maintainer, 27 November 2026), so
    # no path falls back to it, and no refusal names a Python way out. (A
    # host still on Python is refused before this: the engine stage test
    # below and test_installer_retired_daemon.py.)
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 4b. daemon engine", "# -- 4c. create volumes")
        definition = stage[stage.index("function Invoke-EngineHelper"):stage.index("$installedEngine =")]
        stage = stage.replace(definition, "")
        ps = _PowerShell(tmp_path)
        stub = ("function Invoke-EngineHelper {\n"
                f"    Add-Content -LiteralPath '{ps.calls}' -Value ('helper|' + (@($args) -join ' '))\n"
                "    $global:LASTEXITCODE = 0\n"
                f"    if ($args[0] -eq 'detect') {{ return '{installed}' }}\n}}\n"
                "function Get-EnvValue($name) { return $null }\n")
        proc = ps.run(f"$ClientOnly=$false\n$Engine='{flag}'\n$rustBearer=$false\n"
                      f"$Transport='{transport}'\n"
                      "$env:PSEUDOLIFE_MCP_TOKEN=$null\n$env:PSEUDOLIFE_MCP_TOKENS=$null\n"
                      f"$bankExisted=${str(bank).lower()}\n" + stub + stage
                      + "Write-Output \"RESULT:$composeEngine\"\n")
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        stage = _stage(script, "# ── 4b. daemon engine", "# ── 4c. create volumes")
        definition = next(line for line in stage.splitlines() if line.startswith("engine_helper()"))
        stage = stage.replace(definition, "")
        shell = _Shell(variants[0], tmp_path)
        stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
                f'case "$1" in detect) echo {installed} ;; esac; }}\n'
                'step() { echo "STEP: $*"; }\nget_env() { :; }\n')
        proc = shell.run(f"CLIENT_ONLY=''\nENGINE='{flag}'\nRUST_BEARER=''\nTRANSPORT={transport}\n"
                         f"BANK_EXISTED='{'1' if bank else ''}'\n"
                         "unset PSEUDOLIFE_MCP_TOKEN PSEUDOLIFE_MCP_TOKENS\n" + stub + stage
                         + 'echo "RESULT:$COMPOSE_ENGINE"\n')
        calls, output = shell.logged(), proc.stdout + proc.stderr
    assert proc.returncode == 2, output
    assert "cannot mint one" in output and "Nothing was pulled or started" in output
    assert "--engine python" not in output and "-Engine python" not in output, output
    assert "no bearer token for the default Rust daemon" not in output, output
    assert "after the install" not in output, output
    # The cause is the flag this install was given, never missing pip tooling
    # (#1609): the native client needs no pipx or pip.
    assert ("-NoToken" if script.endswith(".ps1") else "--no-token") in output, output
    if script.endswith(".ps1"):
        # A recorded opt-out is cleared only by an explicit -NoToken:$false,
        # printed literally (not PowerShell's expanded "False").
        assert "rerun with -NoToken:$false -Transport shim" in output, output
    else:
        # #1983: bash's recorded opt-out is cleared only by --no-token=0.
        assert "rerun with --no-token=0 --transport shim" in output, output
    assert "pipx" not in output and "pip-capable" not in output, output
    assert [call for call in calls if "prepare" in call] == []


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("token_state,expected", [
    ("minted", "rust"), ("present", "rust"), ("opted-out", "refused"), ("failed", "refused"), ("http", "refused"),
])
def test_the_rust_engine_follows_the_token_the_install_produced(tmp_path, script, token_state, expected):
    # Codex P1 (round 3): stage 4b predicted a bearer that stage 5b never
    # minted (a mint that fails), so the engine follows the token state stage
    # 5b recorded. No default falls back to Python any more: without a bearer
    # a Rust install refuses.
    stage = _stage(script, "# >>> engine token >>>", "# <<< engine token <<<")
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        proc = ps.run("function Step($text) { Write-Output \"STEP: $text\" }\n"
                      "$composeEngine='rust'\n"
                      f"$engineFiles=@('C:\\fixture\\engine.yml')\n$tokenState='{token_state}'\n" + stage
                      + "Write-Output \"RESULT:$composeEngine|$($engineFiles -join ',')\"\n")
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run('step() { echo "STEP: $*"; }\n'
                         "COMPOSE_ENGINE=rust\n"
                         f"engine_files=(/fixture/engine.yml)\nTOKEN_STATE='{token_state}'\n" + stage
                         + 'echo "RESULT:$COMPOSE_ENGINE|${engine_files[*]-}"\n')
        output = proc.stdout + proc.stderr
    assert "python after all" not in output, output
    if expected == "refused":
        # Not a refusal with nothing changed: the image and the models may be here by now.
        assert proc.returncode == 1, output
        assert "needs its bearer token" in output and "Nothing was started" in output
        assert "--engine python" not in output and "-Engine python" not in output, output
        assert "after the install" not in output, output
        # The fix it names clears a recorded opt-out, which a rerun
        # "without" the flag would replay (#1983).
        clear = "-NoToken:$false -Transport shim" if script.endswith(".ps1") else "--no-token=0 --transport shim"
        assert f"rerun with {clear}" in output and "rerun without" not in output, output
        return
    assert proc.returncode == 0, output
    result = next(line for line in output.splitlines() if line.startswith("RESULT:"))
    engine, files = result[len("RESULT:"):].split("|")
    assert engine == expected and files


def _checkout_release():
    return release_version.from_manifest((ROOT / release_version.AUTHORITY).read_text(encoding="utf-8-sig"))


def _foreign_refusal(labels):
    """What the native engine step refuses for this daemon container, or None
    (refuse_foreign_unaccepted in rust/shim/src/cli/installer/engine.rs)."""
    version = _checkout_release()
    if labels is None or labels.get(ENGINE_LABEL) != "rust" or labels.get(RELEASE_LABEL) == version:
        return None
    release = labels.get(RELEASE_LABEL) or "of unknown release"
    return (f"The running Rust daemon {release} has no accepted selection, and this checkout installs {version}; "
            "the installer will not replace it. Remove the container (docker rm -f pseudolife-mcp-daemon; the bank "
            "volumes stay) and rerun. Nothing was started.")


def _fake_docker(tmp_path, labels, calls, free=None):
    """A docker program for the native engine step: `inspect -f {{json
    .Config.Labels}}` answers with the daemon container's labels, any
    `inspect` says there is no such container when ``labels`` is ``None``, and
    anything else fails. With ``free``, a running container's ``df`` shows that
    many KiB. Every call is logged to ``calls`` as ``docker|<args>``."""
    script = tmp_path / "fake_docker.py"
    script.write_text(
        "import json, sys\n"
        f"with open({str(calls)!r}, 'a', encoding='utf-8') as log:\n"
        "    log.write('docker|' + ' '.join(sys.argv[1:]) + '\\n')\n"
        f"labels = json.loads({json.dumps(json.dumps(labels))})\n"
        "if sys.argv[1:2] == ['inspect'] and labels is None:\n"
        "    sys.exit('Error: No such object: pseudolife-mcp-daemon')\n"
        "if sys.argv[1:2] == ['inspect'] and '{{json .Config.Labels}}' in sys.argv:\n"
        "    print(json.dumps(labels))\n"
        "    sys.exit(0)\n"
        f"if sys.argv[1:2] == ['exec'] and {free!r}:\n"
        f"    print('Filesystem 1024-blocks Used Available Capacity Mounted\\noverlay 9 9 {free} 9% /')\n"
        "    sys.exit(0)\n"
        "sys.exit('fake docker: unexpected call')\n", encoding="utf-8")
    if os.name == "nt":
        program = tmp_path / "docker.cmd"
        program.write_text(f'@"{sys.executable}" "{script}" %*\r\n', encoding="utf-8")
    else:
        program = tmp_path / "docker"
        program.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{script}" "$@"\n', encoding="utf-8")
        program.chmod(0o755)
    return str(program)


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("container,flag", [("foreign", ""), ("foreign", "rust"), ("unlabelled", ""),
                                            ("same-release", ""), ("same-release", "rust")])
@pytest.mark.parametrize("transport", ["shim", "http"], ids=["no-token", "http-without-token"])
def test_a_foreign_unfinished_rust_container_is_refused_before_the_bearer(tmp_path, script, container, flag,
                                                                           transport):
    # #1968 case 1: another release's unfinished Rust container meets the
    # same refusal from prepare whatever the token, so the bearer refusal's
    # fixes would only lead to it. The built native client answers every
    # engine step here, against a docker reporting that container's labels.
    binary = require_native_binary()
    labels = {ENGINE_LABEL: "rust", ACTIVATION_LABEL: "fixture-activation"}
    if container == "foreign":
        labels[RELEASE_LABEL] = "0.0.1"
    elif container == "same-release":
        labels[RELEASE_LABEL] = _checkout_release()
    expected = _foreign_refusal(labels)
    assert (expected is None) == (container == "same-release")
    calls = tmp_path / "docker-calls.txt"
    extra = {"PSEUDOLIFE_DOCKER": _fake_docker(tmp_path, labels, calls),
             "PSEUDOLIFE_NATIVE_TEST_BINARY": str(binary)}
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 4b. daemon engine", "# -- 4c. create volumes")
        ps = _PowerShell(tmp_path)
        proc = ps.run(f"$ClientOnly=$false\n$Engine='{flag}'\n$rustBearer=$false\n$Transport='{transport}'\n"
                      "$env:PSEUDOLIFE_MCP_TOKEN=$null\n$env:PSEUDOLIFE_MCP_TOKENS=$null\n"
                      "$bankExisted=$true\n"
                      "function Get-EnvValue($name) { return $null }\n" + stage
                      + "Write-Output \"RESULT:$composeEngine\"\n", extra_env=extra)
        output, python_way = _output(proc), "or rerun with -Engine python."
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        stage = _stage(script, "# ── 4b. daemon engine", "# ── 4c. create volumes")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(f"CLIENT_ONLY=''\nENGINE='{flag}'\nRUST_BEARER=''\nTRANSPORT={transport}\nBANK_EXISTED=1\n"
                         "unset PSEUDOLIFE_MCP_TOKEN PSEUDOLIFE_MCP_TOKENS\nget_env() { :; }\n"
                         + stage + 'echo "RESULT:$COMPOSE_ENGINE"\n', extra_env=extra)
        output, python_way = proc.stdout + proc.stderr, "or rerun with --engine python."
    logged = calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []
    # The real detection ran, and nothing but inspection reached docker.
    assert logged and all(line.startswith("docker|inspect") for line in logged), logged
    if expected is not None:
        assert proc.returncode == 1, output
        assert expected in output, output
        assert "needs its bearer token" not in output, output
    else:
        # The near miss: this checkout's own unfinished install keeps the
        # bearer refusal, and no Python rerun is offered.
        assert proc.returncode == 2, output
        assert "needs its bearer token" in output and "Nothing was pulled or started" in output, output
        assert python_way not in output and "engine python" not in output, output
        assert "docker rm -f" not in output, output
    assert "RESULT:" not in output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("answer", [2, 1], ids=["client-without-the-step", "refused"])
def test_a_client_without_the_foreign_step_leaves_it_to_prepare(tmp_path, script, answer):
    # `engine foreign` joined installer protocol 5 before any release answered
    # 5, so a staged client without it (a usage error, exit 2) must leave the
    # install as it was: the bearer refusal, with prepare refusing a foreign
    # container on the rerun. Its refusal (exit 1) stops the install.
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 4b. daemon engine", "# -- 4c. create volumes")
        definition = stage[stage.index("function Invoke-EngineHelper"):stage.index("$installedEngine =")]
        stage = stage.replace(definition, "")
        ps = _PowerShell(tmp_path)
        stub = ("function Invoke-EngineHelper {\n"
                f"    Add-Content -LiteralPath '{ps.calls}' -Value ('helper|' + (@($args) -join ' '))\n"
                "    $global:LASTEXITCODE = 0\n"
                "    if ($args[0] -eq 'detect') { return 'rust-unaccepted' }\n"
                f"    if ($args[0] -eq 'foreign') {{ [Console]::Error.WriteLine('FOREIGN-ANSWER'); $global:LASTEXITCODE = {answer} }}\n}}\n"
                "function Get-EnvValue($name) { return $null }\n")
        proc = ps.run("$ClientOnly=$false\n$Engine=''\n$rustBearer=$false\n$Transport='shim'\n"
                      "$env:PSEUDOLIFE_MCP_TOKEN=$null\n$env:PSEUDOLIFE_MCP_TOKENS=$null\n"
                      "$engineDefaulted=$false\n$bankExisted=$true\n" + stub + stage
                      + "Write-Output \"RESULT:$composeEngine\"\n")
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        stage = _stage(script, "# ── 4b. daemon engine", "# ── 4c. create volumes")
        definition = next(line for line in stage.splitlines() if line.startswith("engine_helper()"))
        stage = stage.replace(definition, "")
        shell = _Shell(variants[0], tmp_path)
        stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
                f'case "$1" in detect) echo rust-unaccepted ;; foreign) echo FOREIGN-ANSWER >&2; return {answer} ;; esac; }}\n'
                'step() { echo "STEP: $*"; }\nget_env() { :; }\n')
        proc = shell.run("CLIENT_ONLY=''\nENGINE=''\nRUST_BEARER=''\nTRANSPORT=shim\nBANK_EXISTED=1\n"
                         "unset PSEUDOLIFE_MCP_TOKEN PSEUDOLIFE_MCP_TOKENS\n" + stub + stage
                         + 'echo "RESULT:$COMPOSE_ENGINE"\n')
        calls, output = shell.logged(), proc.stdout + proc.stderr
    assert any(call.startswith("helper|foreign --repo") for call in calls), calls
    assert "FOREIGN-ANSWER" in output, output
    if answer == 2:
        assert proc.returncode == 2, output
        assert "needs its bearer token" in output, output
    else:
        assert proc.returncode == 1, output
        assert "needs its bearer token" not in output, output
    assert [call for call in calls if "prepare" in call] == []


def _stage(script, start, end):
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    return source[source.index(start):source.index(end)]


@pytest.mark.parametrize("script,start", [("install-native.sh", "show_generic_snippets() {"),
                                          ("install-native.ps1", "function Show-GenericSnippets {")])
def test_the_generic_snippet_needs_the_native_client_not_pip(script, start):
    # #1609: the stdio-shim snippet a native install prints names the client
    # that install put in place, not `pip install pseudolife-mcp` or pipx.
    source = (ROOT / "ops" / script).read_text(encoding="utf-8").replace("\r\n", "\n")
    body = source[source.index(start):]
    body = body[:body.index("\n}\n")]
    assert ("stdio shim (recommended - per-session identity; needs the native\n"
            "  pseudolife-mcp client, on PATH or by its full path in \"command\"):") in body
    assert "pip install" not in body and "pipx" not in body


def _record_stage(tmp_path, script, engine, compose_engine, helper_exit=0):
    """Run the post-health engine record stage with a logging helper stub."""
    stage = _stage(script, "# >>> engine record >>>", "# <<< engine record <<<")
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        stub = ("function Invoke-EngineHelper {\n"
                f"    Add-Content -LiteralPath '{ps.calls}' -Value ('helper|' + (@($args) -join ' '))\n"
                f"    $global:LASTEXITCODE = {helper_exit}\n"
                "    if ($args[0] -eq 'accept') { return 'accepted' }\n    return 'unrecorded'\n}\n")
        proc = ps.run(f"$Engine='{engine}'\n$composeEngine='{compose_engine}'\n" + stub + stage
                      + "Write-Output 'RESULT:done'\n")
        return proc, ps.logged(), _output(proc)
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    shell = _Shell(variants[0], tmp_path)
    stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
            f'[ "$1" = accept ] && echo accepted || echo unrecorded; return {helper_exit}; }}\n')
    proc = shell.run(f"ENGINE='{engine}'\nCOMPOSE_ENGINE='{compose_engine}'\n" + stub + stage + 'echo "RESULT:done"\n')
    return proc, shell.logged(), proc.stdout + proc.stderr


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("engine,compose_engine,expected", [
    ("", "rust", "accept"), ("rust", "rust", "accept"), ("", "python", None),
])
def test_the_install_accepts_rust_and_records_no_python_choice(tmp_path, script, engine, compose_engine,
                                                               expected):
    # The Python daemon is retired: a host kept on Python (to move after the
    # install) records nothing, and no install writes a Python choice.
    proc, calls, output = _record_stage(tmp_path, script, engine, compose_engine)
    assert proc.returncode == 0, output
    assert "RESULT:done" in output
    recorded = [call.split("|", 1)[1] for call in calls if call.startswith("helper|")]
    assert recorded == ([expected] if expected else []), recorded
    assert not any("choose" in call for call in recorded), recorded
    assert ("Rust daemon selection recorded" in output) == (expected == "accept"), output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("published,origin", [
    ("http://127.0.0.1:8766", "http://127.0.0.1:8766"),
    ("http://[::1]:8765", "http://[::1]:8765"),
    ("http://192.0.2.7:8765", "http://192.0.2.7:8765"),
    # Docker does not say, or the client has no such step.
    ("", "http://127.0.0.1:8765"),
])
def test_the_install_waits_where_docker_publishes_the_daemon(tmp_path, script, published, origin):
    # An override file can publish the daemon on another port. The wait asked
    # 127.0.0.1:8765 all the same and ended with exit 1 on a healthy daemon.
    end = "    # >>> engine record >>>"
    stage = _stage(script, "# A client-only install checked the remote daemon", end)
    said = f"Healthy: {origin}/health (Console: {origin}/ui/)"
    # Only another computer's address may be asked for through a proxy.
    here, unset = "192.0.2.7" not in origin, "'unset'"
    direct = "--noproxy * " if here else ""
    if script.endswith(".ps1"):
        proc = _PowerShell(tmp_path).run(
            "function Invoke-NativeHelper {\n"
            f"    if (\"$args\" -ne 'published-address') {{ throw 'step' }}\n    $global:LASTEXITCODE = {0 if published else 2}\n"
            f"    '{published}'\n}}\n"
            f"function Invoke-RestMethod($Uri, $TimeoutSec, [switch]$NoProxy, $MaximumRedirection = 'unset') {{ if ($Uri -ne '{origin}/health' -or $NoProxy -ne ${here} -or $MaximumRedirection -ne {0 if here else unset}) {{ throw 'nothing answers' }}\n"
            "    [pscustomobject]@{ status = 'ok'; ready = $true }\n}\n"
            "function Test-LoopbackUrl($url) { $url -notlike '*192.0.2.7*' }\n"
            "function Start-Sleep { if (++$script:tries -gt 4) { exit 3 } }\n"
            "$tries = 0\n$ClientOnly = $false\n$composePlan = ''\n$composeEngine = 'rust'\n" + stage + "}\n")
        assert proc.returncode == 0, _output(proc)
        assert said in _output(proc)
        return
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    proc = _Shell(variants[0], tmp_path).run(
        f"native_helper() {{ [ \"$*\" = published-address ] || return 9; echo '{published}'; return {0 if published else 2}; }}\n"
        f"curl() {{ case \"$*\" in '{direct}-gfsS --max-time 3 {origin}/health') echo '{{\"status\": \"ok\", \"ready\": true}}' ;; *) return 7 ;; esac; }}\n"
        "is_loopback_url() { case \"$1\" in *192.0.2.7*) return 1 ;; esac; }\n"
        "tries=0\nsleep() { tries=$((tries + 1)); [ $tries -lt 5 ] || exit 3; }\n"
        "CLIENT_ONLY=''\nCOMPOSE_ENGINE=rust\n" + stage + "fi\n", strict="set -euo pipefail")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert said in proc.stdout


@pytest.mark.parametrize("script,stops_on_errors", [
    ("install-native.sh", False), ("install-native.ps1", False), ("install-native.ps1", True),
])
@pytest.mark.parametrize("code", [0, 1, 2])
def test_a_client_without_an_address_does_not_stop_the_wait(tmp_path, script, code, stops_on_errors):
    # A real program, because only one of those meets PowerShell's setting that
    # ends a script on a nonzero exit code, and its handling of stderr.
    published = "http://127.0.0.1:8766"
    origin = published if code == 0 else "http://127.0.0.1:8765"
    stage = _stage(script, "# A client-only install checked the remote daemon", "    # >>> engine record >>>")
    said = f"Healthy: {origin}/health (Console: {origin}/ui/)"
    answer = f"echo {published}" if code == 0 else "echo no address here>&2"
    if os.name == "nt":
        program = tmp_path / "client.cmd"
        program.write_text(f"@echo off\n{answer}\nexit /b {code}\n", encoding="ascii")
    else:
        program = tmp_path / "client"
        program.write_text(f"#!/bin/sh\n{answer}\nexit {code}\n", encoding="ascii")
        program.chmod(0o755)
    if script.endswith(".ps1"):
        helper = _stage(script, "function Invoke-NativeHelper {", "# <<< native client <<<")
        proc = _PowerShell(tmp_path).run(
            "$ErrorActionPreference = 'Stop'\n"
            f"$PSNativeCommandUseErrorActionPreference = ${str(stops_on_errors).lower()}\n"
            f"$nativeStaged = $null\n$nativeHelper = '{program}'\n" + helper +
            f"function Invoke-RestMethod($Uri, $TimeoutSec) {{ if ($Uri -ne '{origin}/health') {{ throw 'nothing answers' }}\n"
            "    [pscustomobject]@{ status = 'ok'; ready = $true }\n}\n"
            "function Test-LoopbackUrl($url) { $url -like 'http://127.*' }\n"
            "function Start-Sleep { if (++$script:tries -gt 4) { exit 3 } }\n"
            "$tries = 0\n$ClientOnly = $false\n$composePlan = ''\n$composeEngine = 'rust'\n" + stage +
            "    \"PREFERENCE:$PSNativeCommandUseErrorActionPreference $ErrorActionPreference\"\n}\n")
        assert proc.returncode == 0, _output(proc)
        assert said in _output(proc)
        # Only that one call runs with settings of its own.
        assert f"PREFERENCE:{stops_on_errors} Stop" in _output(proc)
        return
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    if os.name == "nt":
        program = tmp_path / "client"
        program.write_text(f"#!/bin/sh\n{answer}\nexit {code}\n", encoding="ascii", newline="\n")
    proc = _Shell(variants[0], tmp_path).run(
        f"native_helper() {{ sh '{program.as_posix()}' \"$@\"; }}\n"
        f"curl() {{ case \"$*\" in *' {origin}/health') echo '{{\"status\": \"ok\", \"ready\": true}}' ;; *) return 7 ;; esac; }}\n"
        "is_loopback_url() { case \"$1\" in http://127.*) return 0 ;; esac; return 1; }\n"
        "tries=0\nsleep() { tries=$((tries + 1)); [ $tries -lt 5 ] || exit 3; }\n"
        "CLIENT_ONLY=''\nCOMPOSE_ENGINE=rust\n" + stage + "fi\n", strict="set -euo pipefail")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert said in proc.stdout


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_a_refused_engine_record_stops_the_install(tmp_path, script):
    proc, calls, output = _record_stage(tmp_path, script, "", "rust", helper_exit=1)
    assert proc.returncode == 1, output
    assert "RESULT:done" not in output
    assert [call for call in calls if call.startswith("helper|")] == ["helper|accept"]


# The rows test_installer_retired_daemon.py's engine stage tests leave out: an
# explicit --engine rust, a checkout-mode Rust daemon, this checkout's own
# unfinished Rust install, and what each step line says.
@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("installed,flag,bank,compose_engine", [
    ("none", "rust", "", "rust"),
    ("python", "rust", "1", None),
    ("python", "", "", None),
    ("rust", "rust", "1", "rust"),
    ("rust-checkout", "", "1", "rust-checkout"),
    ("rust-unaccepted", "", "1", "rust"),
])
def test_engine_stage_keeps_the_installed_engine_and_refuses_python(tmp_path, script, installed, flag, bank,
                                                                    compose_engine):
    # A host still on the retired Python daemon is refused here too (the
    # retired daemon block refuses it first; maintainer ruling N12, option A),
    # whatever --engine says, before anything is prepared.
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 4b. daemon engine", "# -- 4c. create volumes")
        # The refusal the retired daemon block defines.
        retired = _stage(script, "# >>> retired daemon >>>", "# <<< retired daemon <<<")
        stage = retired[:retired.index("if (-not $ClientOnly)")] + stage
        definition = stage[stage.index("function Invoke-EngineHelper"):stage.index("$installedEngine =")]
        ps = _PowerShell(tmp_path)
        stub = ("function Invoke-EngineHelper {\n"
                f"    Add-Content -LiteralPath '{ps.calls}' -Value ('helper|' + (@($args) -join ' '))\n"
                "    $global:LASTEXITCODE = 0\n"
                f"    if ($args[0] -eq 'detect') {{ return '{installed}' }}\n"
                "    if ($args[4] -ne 'python') { return 'C:\\fixture\\engine.yml' }\n}\n")
        proc = ps.run(f"$ClientOnly=$false\n$Engine='{flag}'\n$rustBearer=$true\n"
                      "$env:PSEUDOLIFE_MCP_TOKEN='fixture-bearer'\n"
                      f"$bankExisted=${'true' if bank else 'false'}\n" + stub
                      + stage.replace(definition, "")
                      + "Write-Output \"RESULT:$composeEngine|$($engineFiles -join ',')\"\n")
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        stage = _stage(script, "# ── 4b. daemon engine", "# ── 4c. create volumes")
        retired = _stage(script, "# >>> retired daemon >>>", "# <<< retired daemon <<<")
        stage = retired[:retired.index('if [ -z "$CLIENT_ONLY" ]')] + stage
        definition = next(line for line in stage.splitlines() if line.startswith("engine_helper()"))
        shell = _Shell(variants[0], tmp_path)
        stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
                f'case "$1" in detect) echo {installed} ;; prepare) [ "$5" = python ] || echo /fixture/engine.yml ;; esac; }}\n')
        proc = shell.run(f"CLIENT_ONLY=''\nENGINE='{flag}'\nRUST_BEARER=1\nBANK_EXISTED='{bank}'\n"
                         "PSEUDOLIFE_MCP_TOKEN=fixture-bearer\n" + stub
                         + stage.replace(definition, "")
                         + 'echo "RESULT:$COMPOSE_ENGINE|${engine_files[*]-}"\n')
        calls, output = shell.logged(), proc.stdout + proc.stderr
    if compose_engine is None:
        assert proc.returncode == 1, output
        assert RUNNING in output, output
        assert "RESULT:" not in output
        assert not [call for call in calls if call.startswith("helper|prepare")]
        return
    assert proc.returncode == 0, output
    result = next(line for line in output.splitlines() if line.startswith("RESULT:"))
    engine, files = result[len("RESULT:"):].split("|")
    assert engine == compose_engine and files
    # The engine prepared is the one composed, with the checkout it runs from.
    [prepare] = [call for call in calls if call.startswith("helper|prepare")]
    assert prepare.split("--engine ", 1)[1].split()[0] == compose_engine, prepare
    assert "--repo " in prepare and "--default" not in prepare, prepare
    shown = compose_engine.removesuffix("-checkout")
    if installed in ("none", "rust-unaccepted"):
        assert f"Daemon engine: {shown}" in output and "unchanged" not in output, output
    else:
        assert f"Daemon engine unchanged: {shown}" in output, output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("answer", [0, 10, 12, 1, None],
                         ids=["model-in-its-volume", "extractor-stays-on-the-old-image", "on-the-users-image", "refused",
                              "no-local-extractor"])
def test_compose_and_planner_carry_the_engine_overlays(tmp_path, script, answer):
    """The local extractor's model is settled first (`installer
    extractor-model`): one that stays on an older release's image is one
    overlay more, after the engine's."""
    keep = {10: "docker-compose.keep-extractor.yml", 12: "docker-compose.keep-extractor-build.yml"}.get(answer)
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 7. bring the stack up", "# -- 8b. Claude Code plugin")
        ps = _PowerShell(tmp_path)
        state = (f"function Invoke-InstallerState {{ Add-Content -LiteralPath '{ps.calls}' -Value ('state|' + (@($args) -join ' ')); "
                 "'{\"action\":\"start\"}' }\n")
        proc = ps.run("$ClientOnly=$false\n$composeEngine='rust'\n$envFile='fixture.env'\n$composeFile='fixture.yml'\n"
                      f"$repo='/repo'\nfunction Test-ExtractorDisablesSidecar {{ ${str(answer is None).lower()} }}\n"
                      "$overrideFile='missing.yml'\n$engineFiles=@('C:\\fixture\\engine.yml')\n"
                      + state + ps.stub_function("docker")
                      + f"function Invoke-NativeHelper {{ Add-Content -LiteralPath '{ps.calls}' -Value ('Invoke-NativeHelper|' + ($args -join ' ')); "
                      f"$global:LASTEXITCODE = if ($args[0] -eq 'extractor-model') {{ {answer or 0} }} else {{ 0 }} }}\n" + stage)
        calls, output, overlay = ps.logged(), _output(proc), "C:\\fixture\\engine.yml"
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        stage = _stage(script, "# ── 7. bring the stack up", "# ── 8b. Claude Code plugin")
        proc = shell.run("CLIENT_ONLY=''\nCOMPOSE_ENGINE=rust\nenv_file=fixture.env\ncompose_file=fixture.yml\n"
                         "override_file=missing.yml\nengine_files=(/fixture/engine.yml)\n"
                         "repo=/repo\nset -euo pipefail\n"
                         f"extractor_disables_sidecar() {{ {'true' if answer is None else 'false'}; }}\n"
                         # It reads what it is given, or the writer fails on a closed pipe now and then.
                         'installer_state() { case "$*" in *--expected-stdin*) cat >/dev/null ;; esac;'
                         ' printf "state|%s\\n" "$*" >>"$CALL_LOG"; echo \'{"action":"start"}\'; }\n'
                         'native_helper() { if [ "$1" = json-field ]; then cat >/dev/null; echo start;'
                         ' else printf "Invoke-NativeHelper|%s\\n" "$*" >>"$CALL_LOG"; fi;'
                         f' if [ "$1" = extractor-model ]; then return {answer or 0}; fi; }}\n'
                         + stage)
        calls, output, overlay = shell.logged(), proc.stdout + proc.stderr, "/fixture/engine.yml"
    settled = [call for call in calls if call.startswith("Invoke-NativeHelper|extractor-model ")]
    assert len(settled) == (answer is not None), calls
    if settled:
        assert calls[0] == settled[0] and f"--overlay {overlay}" in settled[0], calls
    if answer == 1:
        assert proc.returncode == 1 and len(calls) == 1, (output, calls)
        return
    assert proc.returncode == 0, output
    # The native step brings the stack up (issue #2363) with the same files.
    [up_call] = [call for call in calls if call.startswith("Invoke-NativeHelper|postgres ")]
    assert f"--overlay {overlay}" in up_call
    assert not [call for call in calls if call.startswith("docker|")], calls
    planner = [call for call in calls if call.startswith("state|")]
    assert len(planner) == 2 and all(f"--overlay {overlay}" in call for call in planner)
    for call in (up_call, *planner):
        assert call.count("--overlay ") == 1 + bool(keep), call
        assert not keep or call.replace("\\", "/").endswith(f"--overlay /repo/ops/{keep}"), call


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("case", ["client-only", "no-token", "http-without-token", "allowed", "http-with-token",
                                  "http-env-token"])
def test_engine_flag_refusals(tmp_path, script, case):
    client, token = case == "client-only", case == "no-token"
    http = case.startswith("http")
    # A bearer exported in the caller's environment reaches Compose too.
    extra = {"PSEUDOLIFE_MCP_TOKEN": "fixture"} if case == "http-env-token" else {}
    env = tmp_path / "fixture.env"
    env.write_text("PSEUDOLIFE_MCP_TOKEN=fixture\n" if case == "http-with-token" else "# no token\n")
    stage = _stage(script, "# >>> engine flag >>>", "# <<< engine flag <<<")
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        # PowerShell's ValidateSet lets "Rust" through: the block lowercases it.
        proc = ps.run(f"$ClientOnly=${str(client).lower()}\n$NoToken=${str(token).lower()}\n$Engine='Rust'\n"
                      f"$Transport='{'http' if http else 'shim'}'\n$envFile='{env}'\n"
                      + stage + "Write-Output \"ENGINE:$Engine\"\n", extra_env=extra)
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(f"CLIENT_ONLY='{'1' if client else ''}'\nNO_TOKEN='{'1' if token else ''}'\n"
                         f"TRANSPORT={'http' if http else 'shim'}\nenv_file='{shell.path(env)}'\n"
                         "ENGINE=rust\n" + stage + 'echo "ENGINE:$ENGINE"\n', extra_env=extra)
        output = proc.stdout + proc.stderr
    if case in ("allowed", "http-with-token", "http-env-token"):
        assert proc.returncode == 0, output
        assert "ENGINE:rust" in output
    else:
        assert proc.returncode == 2, output
        assert ("client-only" if client else "token") in output.lower()
        assert "Nothing was changed" in output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_engine_python_is_refused_before_anything_changes(tmp_path, script):
    # The Python daemon is retired (maintainer, 27 November 2026): the
    # installer refuses --engine python in its flag block, before preflight,
    # so nothing is pulled, created or switched; the near miss --engine rust
    # passes the same block (test_engine_flag_refusals "allowed").
    stage = _stage(script, "# >>> engine flag >>>", "# <<< engine flag <<<")
    env = tmp_path / "fixture.env"
    env.write_text("PSEUDOLIFE_MCP_TOKEN=fixture\n")
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        # ValidateSet lets "Python" through: the block lowercases it first.
        proc = ps.run("$ClientOnly=$false\n$NoToken=$false\n$Engine='Python'\n"
                      f"$Transport='shim'\n$envFile='{env}'\n"
                      + stage + "Write-Output \"ENGINE:$Engine\"\n")
        output, flag = _output(proc), "-Engine python"
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(f"CLIENT_ONLY=''\nNO_TOKEN=''\nTRANSPORT=shim\nenv_file='{shell.path(env)}'\n"
                         "ENGINE=python\n" + stage + 'echo "ENGINE:$ENGINE"\n')
        output, flag = proc.stdout + proc.stderr, "--engine python"
    assert proc.returncode == 2, output
    # Option A (1 December 2026): the installer moves no Python host, so the
    # text names the update that does.
    assert output.strip().splitlines()[-1] == (
        f"{flag} is retired: the Python daemon gets no more fixes, so this installer runs only the Rust daemon; "
        f"pseudolife-mcp update moves a host still on Python to it. Drop {flag}. Nothing was changed."), output
    assert "ENGINE:" not in output, output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_no_volume_is_created_before_the_engine_stage_can_refuse(script):
    # A refused Rust install must leave nothing a rerun's preflight would refuse.
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    engine = source.index("# >>> daemon engine >>>")
    create = source.index("# >>> create volumes >>>")
    assert engine < create
    calls = [i for i, line in enumerate(source.splitlines()) if line.strip().startswith("docker volume create")]
    assert len(calls) == 1
    assert calls[0] > len(source[:create].splitlines())


@pytest.mark.parametrize("script,flag,first", [
    ("install-native.sh", "# >>> engine flag >>>", "# ── 1. provider selection"),
    ("install-native.ps1", "# >>> engine flag >>>", "# -- 1. provider selection"),
])
def test_the_engine_flag_is_checked_after_client_only_is_inferred(script, flag, first):
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    inferred = source.rindex("CLIENT_ONLY=1" if script.endswith(".sh") else "$script:ClientOnly = [switch]$true")
    assert inferred < source.index(flag) < source.index(first)


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("engine", ["python", "rust"])
def test_the_container_probe_uses_what_the_daemon_image_has(tmp_path, script, engine):
    # The Rust image has curl and no Python.
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    if script.endswith(".ps1"):
        start = source.index("function Invoke-EndpointContainerProbe")
        end = source.index("\n}\n", start) + 3
        ps = _PowerShell(tmp_path)
        proc = ps.run(f"$composeEngine='{engine}'\n$Extractor='endpoint'\n$ExtractorUrl='http://127.0.0.1:11434/v1'\n"
                      "function ConvertTo-ExtractorContainerUrl($u) { 'http://host.docker.internal:11434/v1' }\n"
                      "function Test-LinuxHost { $false }\n" + ps.stub_function("docker") + source[start:end]
                      + "Invoke-EndpointContainerProbe\n")
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        start = source.index("container_http_probe() {")
        end = source.index("\n}\n", source.index("    esac", start)) + 3
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(f"COMPOSE_ENGINE={engine}\n" + source[start:end]
                         + "container_http_probe http://host.docker.internal:11434/v1\n")
        calls, output = shell.logged(), proc.stdout + proc.stderr
    [probe] = [call for call in calls if call.startswith("docker|exec")]
    # The daemon asks a server on this computer without a proxy.
    assert (" curl --noproxy * " in probe) == (engine == "rust"), output
    assert (" python " in probe) == (engine == "python"), output


@pytest.mark.parametrize("script,call", [("install-native.sh", 'engine_helper detect --repo "$repo"'),
                                         ("install-native.ps1", "Invoke-EngineHelper detect --repo $repo")])
def test_the_installer_passes_the_engine_step_its_repo(script, call):
    # detect needs the checkout to see a checkout-mode selection after `down`.
    assert call in (ROOT / "ops" / script).read_text(encoding="utf-8")


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("case", ["no-bearer", "rust-unavailable"])
def test_no_default_falls_back_to_python(tmp_path, script, case):
    # The Python daemon is retired: without a bearer the install refuses
    # before it asks for anything, and an engine step that prepares no Rust
    # overlay stops the install instead of starting the base file's image.
    bearer = case != "no-bearer"
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 4b. daemon engine", "# -- 4c. create volumes")
        definition = stage[stage.index("function Invoke-EngineHelper"):stage.index("$installedEngine =")]
        ps = _PowerShell(tmp_path)
        stub = ("function Invoke-EngineHelper {\n"
                f"    Add-Content -LiteralPath '{ps.calls}' -Value ('helper|' + (@($args) -join ' '))\n"
                "    $global:LASTEXITCODE = 0\n"
                "    if ($args[0] -eq 'detect') { return 'none' }\n}\n")
        proc = ps.run(f"$ClientOnly=$false\n$Engine=''\n$rustBearer=${str(bearer).lower()}\n"
                      "$env:PSEUDOLIFE_MCP_TOKEN='fixture-bearer'\n"
                      "$bankExisted=$false\n" + stub + stage.replace(definition, "")
                      + "Write-Output \"RESULT:$composeEngine\"\n")
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        stage = _stage(script, "# ── 4b. daemon engine", "# ── 4c. create volumes")
        definition = next(line for line in stage.splitlines() if line.startswith("engine_helper()"))
        shell = _Shell(variants[0], tmp_path)
        # The engine step's prepare prints no overlay: Rust was unavailable.
        stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
                'case "$1" in detect) echo none ;; esac; }\n')
        proc = shell.run(f"CLIENT_ONLY=''\nENGINE=''\nRUST_BEARER='{'1' if bearer else ''}'\nBANK_EXISTED=''\n"
                         "PSEUDOLIFE_MCP_TOKEN=fixture-bearer\n" + stub
                         + stage.replace(definition, "") + 'echo "RESULT:$COMPOSE_ENGINE"\n')
        calls, output = shell.logged(), proc.stdout + proc.stderr
    assert "RESULT:" not in output, output
    prepares = [call for call in calls if "prepare" in call]
    if not bearer:
        assert proc.returncode == 2, output
        assert "needs its bearer token" in output and prepares == [], output
        return
    assert proc.returncode == 1, output
    assert "prepared no Rust daemon overlay" in output, output
    [prepare] = prepares
    assert "--engine rust" in prepare and "--default" not in prepare, prepare


# -- the native engine step itself, against a fixture docker -----------------
# What the installers rely on from `pseudolife-mcp installer engine` that no
# Rust test pins (rust/shim/tests/cli_installer_contract.rs holds `foreign`).

def _engine_step(tmp_path, binary, labels, *args, repo=None, free=None):
    from tests.test_installer_existing_upgrade_native import _fixture_env
    calls = tmp_path / "docker-calls.txt"
    env = _fixture_env(tmp_path / "env")
    env.update(PSEUDOLIFE_DOCKER=_fake_docker(tmp_path, labels, calls, free),
               PSEUDOLIFE_MCP_DATA_DIR=str(tmp_path / "data"))
    argv = [str(binary), "installer", "engine", *args] + (["--repo", str(repo)] if repo else [])
    proc = subprocess.run(argv, capture_output=True, text=True, timeout=60, env=env, check=False)
    return proc, calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []


def _fixture_repo(tmp_path, version):
    repo = tmp_path / "checkout"
    (repo / "rust" / "shim").mkdir(parents=True)
    (repo / "rust" / "shim" / "Cargo.toml").write_text(
        f'[package]\nname = "pseudolife-stdio"\nversion = "{version}"\n', encoding="utf-8")
    return repo


@pytest.mark.parametrize("labels,record,expected", [
    (None, None, "none"),
    ({ENGINE_LABEL: "python"}, None, "python"),
    ({ENGINE_LABEL: "rust", CHECKOUT_LABEL: "/fixture/checkout", ACTIVATION_LABEL: "a"}, None, "rust-checkout"),
    ({ENGINE_LABEL: "rust", RELEASE_LABEL: "0.0.1", ACTIVATION_LABEL: "a"}, None, "rust-unaccepted"),
    # With its container removed, the checkout's own selection still counts.
    (None, "data/update-engine/docker-compose.engine.json", "rust-checkout"),
    (None, "data/update-engine/docker-compose.python-accepted.json", "python"),
], ids=["none", "python", "rust-checkout", "rust-unaccepted", "checkout-selection", "python-accepted"])
def test_the_engine_step_detects_the_installed_engine(tmp_path, labels, record, expected):
    binary = require_native_binary()
    repo = _fixture_repo(tmp_path, "0.23.0")
    if record:
        (repo / record).parent.mkdir(parents=True, exist_ok=True)
        (repo / record).write_text("{}", encoding="utf-8")
    proc, calls = _engine_step(tmp_path, binary, labels, "detect", repo=repo)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == expected + "\n"
    assert calls and all(call.startswith("docker|inspect") for call in calls), calls
    if record:
        # Without the checkout, its selection is not seen.
        proc, _ = _engine_step(tmp_path, binary, labels, "detect")
        assert proc.stdout == "none\n", proc.stderr


def test_the_engine_step_never_rebuilds_a_checkout_mode_daemon(tmp_path):
    binary = require_native_binary()
    repo = _fixture_repo(tmp_path, "0.23.0")
    proc, calls = _engine_step(tmp_path, binary, None, "prepare", "--engine", "rust-checkout", repo=repo)
    assert proc.returncode == 1, proc.stderr
    assert proc.stdout == ""
    # Quoted as the shell needs it (the fixture path holds no quote).
    assert f"pseudolife-mcp update --checkout '{repo}'" in proc.stderr and "Nothing was started" in proc.stderr
    assert calls == []


def test_an_unreleased_checkout_is_refused_before_anything_is_pulled(tmp_path):
    binary = require_native_binary()
    repo = _fixture_repo(tmp_path, "0.23.0.dev1")
    proc, calls = _engine_step(tmp_path, binary, None, "prepare", "--engine", "rust", repo=repo)
    assert proc.returncode == 1, proc.stderr
    assert "check out a release tag" in proc.stderr and "Nothing was started" in proc.stderr, proc.stderr
    assert calls and all(call.startswith("docker|inspect") for call in calls), calls
    assert not (tmp_path / "data" / "update-engine" / "docker-compose.engine-installer.yml").exists()


PG_RELEASE = "ghcr.io/pseudogiant-xr/pseudolife-pg"


def _postgres_step(tmp_path, *, container=None, here=(), override=None, pull=0, silent="", env_file=False,
                   accepted=None):
    """`engine prepare` against a docker that has the images in ``here``. ``container`` is the image that
    PostgreSQL's container was made from, ``override`` what the user's override file makes of the service,
    ``silent`` a command that Docker does not answer and ``accepted`` the release that this host runs, where it is
    not the checkout's. With ``env_file`` a service names an env file that is not there yet, which Compose only
    passes over when it does not interpolate."""
    from tests.test_installer_existing_upgrade_native import _fixture_env
    binary = require_native_binary()
    repo = _fixture_repo(tmp_path, "1.2.3")
    (repo / "ops").mkdir()
    (repo / "ops" / "docker-compose.yml").write_text("services: {}\n", encoding="utf-8")
    service = {"image": "pseudolife-pg:18", "build": {"context": str(repo / "ops"), "dockerfile": "Dockerfile.pg"},
               "volumes": [{"type": "volume", "source": "bank", "target": "/var/lib/postgresql"}]}
    config = {"services": {"pseudolife-pg": {**service, **(override or {})}}, "volumes": {"bank": {"name": "the-bank"}}}
    calls = tmp_path / "docker-calls.txt"
    env = _fixture_env(tmp_path / "env")
    env.update(PSEUDOLIFE_DOCKER=_fake_docker(tmp_path, None, calls), PSEUDOLIFE_MCP_DATA_DIR=str(tmp_path / "data"))
    if accepted:
        record = tmp_path / "data" / "update-engine" / "docker-compose.release-accepted.json"
        record.parent.mkdir(parents=True)
        labels = {ENGINE_LABEL: "rust", RELEASE_LABEL: accepted, ACTIVATION_LABEL: "a"}
        record.write_text(json.dumps({"services": {"pseudolife-daemon": {
            "image": f"ghcr.io/pseudogiant-xr/pseudolife-mcp-rust:{accepted}", "labels": labels}}}), encoding="utf-8")
    fake = tmp_path / "fake_docker.py"
    head = fake.read_text(encoding="utf-8").split("if sys.argv[1:2] == ['inspect'] and labels is None")[0]
    fake.write_text(head + f"""
args, line = sys.argv[1:], ' '.join(sys.argv[1:])
if {silent!r} and line.startswith({silent!r}):
    sys.exit('Cannot connect to the Docker daemon')
if args[0] == 'info':
    print('x86_64')
elif 'df' in args or args[0] == 'start':
    print('/dev/x 99999999 1 99999998 1% /')
elif args[0] == 'compose' and {env_file!r} and '--no-interpolate' not in args:
    sys.exit('env file ops/.env not found')
elif args[0] == 'compose':
    print({json.dumps(config)!r})
elif args[0] == 'inspect' and args[-1] == 'pseudolife-mcp-postgres' and {container!r}:
    print({container!r})
elif args[0] == 'inspect':
    sys.exit('Error: No such object: ' + args[-1])
elif args[:2] == ['image', 'inspect'] and args[-1] not in {list(here)!r}:
    sys.exit('Error: No such image: ' + args[-1])
elif args[0] == 'pull' and {PG_RELEASE!r} in line:
    sys.exit({pull!r})
""", encoding="utf-8")
    proc = subprocess.run([str(binary), "installer", "engine", "prepare", "--engine", "rust", "--repo", str(repo)],
                          capture_output=True, text=True, timeout=60, env=env, check=False)
    overlays = [line for line in proc.stdout.splitlines() if "engine-postgres" in line]
    pulled = [line for line in calls.read_text(encoding="utf-8").splitlines() if f"pull {PG_RELEASE}" in line]
    return proc, overlays, pulled


@pytest.mark.parametrize("state", [
    {}, {"here": [f"{PG_RELEASE}:18-1.2.3"], "pull": 1},
    # An override with `env_file: .env`, which the installer writes after this step.
    {"env_file": True},
], ids=["clean-machine", "image-here-and-no-network", "env-file-not-there-yet"])
def test_a_first_install_names_the_releases_postgresql_image(tmp_path, state):
    # Issue #2226: it built one from the checkout, on a base that moves with its publisher.
    proc, overlays, pulled = _postgres_step(tmp_path, **state)
    assert proc.returncode == 0, proc.stderr
    [overlay] = overlays
    # After the daemon's, under a name that update takes for an overlay of its own and drops.
    assert proc.stdout.splitlines()[1] == overlay
    assert overlay.endswith("docker-compose.engine-postgres-18-1.2.3.yml") and "update-engine" in overlay
    with open(overlay, encoding="utf-8") as written:
        text = written.read()
    assert f'image: "{PG_RELEASE}:18-1.2.3"' in text and "build: !reset null" in text
    assert len(pulled) == (0 if state.get("pull") else 1)


@pytest.mark.parametrize("here", [True, False], ids=["its-image-here", "its-image-removed"])
def test_a_removed_container_without_a_local_build_returns_on_the_accepted_release(tmp_path, here):
    # After `docker compose down`, from a checkout of another release.
    images = [f"{PG_RELEASE}:18-1.2.3", *([f"{PG_RELEASE}:18-1.1.0"] if here else [])]
    proc, overlays, pulled = _postgres_step(tmp_path, accepted="1.1.0", here=images)
    assert proc.returncode == 0, proc.stderr
    with open(overlays[0], encoding="utf-8") as written:
        assert f'image: "{PG_RELEASE}:18-1.1.0"' in written.read()
    assert len(pulled) == (0 if here else 1)


@pytest.mark.parametrize("tag", ["18", "18-1.2.3", "18-1.1.0", "18-1.1.0-pre-update-pl-" + "a" * 64 + "-20261231-101112"])
def test_a_rerun_keeps_the_release_image_postgresql_runs(tmp_path, tag):
    # The checkout's own file would take it back to a local build.
    proc, overlays, pulled = _postgres_step(tmp_path, container=f"{PG_RELEASE}:{tag}", here=["pseudolife-pg:18"])
    assert proc.returncode == 0, proc.stderr
    with open(overlays[0], encoding="utf-8") as written:
        assert f'image: "{PG_RELEASE}:{tag}"' in written.read()
    assert pulled == []


@pytest.mark.parametrize("state", [
    {"container": "pseudolife-pg:18"},
    # No container beside a local build: as before issue #2226, whatever else is here. Which image the bank ran
    # last is not known (issue #2407).
    {"here": ["pseudolife-pg:18"]},
    {"accepted": "1.1.0", "here": ["pseudolife-pg:18", f"{PG_RELEASE}:18-1.1.0", f"{PG_RELEASE}:18-1.2.3"]},
    {"override": {"image": "my-postgres:18"}},
    {"override": {"build": {"context": "/elsewhere", "dockerfile": "Dockerfile.pg"}}},
    {"container": f"{PG_RELEASE}:18-1.1.0", "override": {"image": f"{PG_RELEASE}:18-1.0.0"}},
], ids=["built-by-an-older-installer", "its-container-removed", "updated-and-its-container-removed", "image-of-the-users",
        "recipe-of-the-users", "image-pinned-by-the-user"])
def test_a_postgresql_that_is_not_ours_to_choose_stays_with_its_files(tmp_path, state):
    proc, overlays, pulled = _postgres_step(tmp_path, **state)
    assert proc.returncode == 0, proc.stderr
    assert overlays == [] and pulled == []
    assert len(proc.stdout.splitlines()) == 1  # the daemon's overlay


@pytest.mark.parametrize("state,said", [
    ({"pull": 1}, f"Cannot pull {PG_RELEASE}:18-1.2.3"),
    ({"silent": "inspect -f {{.Config.Image}}"}, "Docker did not say"),
    ({"silent": "image inspect"}, "Cannot inspect"),
    ({"silent": "compose"}, "Cannot render the stack's Compose configuration"),
], ids=["no-network", "container", "image", "definition"])
def test_an_install_that_cannot_settle_postgresqls_image_starts_nothing(tmp_path, state, said):
    proc, _, _ = _postgres_step(tmp_path, **state)
    assert proc.returncode == 1 and proc.stdout == "", proc.stdout
    assert said in proc.stderr and "Nothing was started" in proc.stderr, proc.stderr


@pytest.mark.parametrize("free", [None, 1_000_000], ids=["no-container", "full-disk"])
def test_the_disk_is_judged_by_a_running_container_or_by_the_install_script(tmp_path, free):
    """Without a container the script has measured Docker's folder, or said
    that it cannot; the engine step does not say a second, other thing."""
    binary = require_native_binary()
    repo = _fixture_repo(tmp_path, "0.23.0")
    proc, calls = _engine_step(tmp_path, binary, None, "prepare", "--engine", "rust", repo=repo, free=free)
    assert proc.returncode == 1 and "Nothing was started" in proc.stderr, proc.stderr
    assert "could not be checked" not in proc.stderr, proc.stderr
    assert any(call.startswith("docker|pull") for call in calls) == (free is None), calls
    assert ("Docker storage" in proc.stderr) == (free is not None), proc.stderr


# #1983 / #1950: a --no-token an earlier bash run recorded in ops/.env is
# replayed on every rerun, so the clearing flag has to reach the replay. Each
# case runs the installer's own argument loop, recorded-choices replay
# (answered by the built native client), engine-flag block and stage 4b in
# order, with no bearer flag injected, so the refusal comes from the recorded
# choice itself.
NO_TOKEN_RECORD = {"PSEUDOLIFE_INSTALL_EXTRACTOR": "sidecar", "PSEUDOLIFE_INSTALL_MODEL": "",
                   "PSEUDOLIFE_INSTALL_EXTRACTOR_URL": "", "PSEUDOLIFE_INSTALL_SHIM_PORT": "8082",
                   "PSEUDOLIFE_INSTALL_CLIENT": "codex", "PSEUDOLIFE_INSTALL_BANK_LOCATION": "local",
                   "PSEUDOLIFE_INSTALL_INSTRUCTIONS": "skip", "PSEUDOLIFE_INSTALL_CODEX_HOOKS": "skip",
                   "PSEUDOLIFE_INSTALL_CLAUDE_PLUGIN": "skip", "PSEUDOLIFE_INSTALL_CLAUDE_LEGACY_HOOKS": "keep",
                   "PSEUDOLIFE_INSTALL_TRANSPORT": "shim", "PSEUDOLIFE_INSTALL_NO_TOKEN": "1"}
MANAGED_BEGIN = "# >>> pseudolife-mcp install (managed block — installer rewrites between markers) >>>"
MANAGED_END = "# <<< pseudolife-mcp install <<<"


def _rerun_through_stage_4b(shell, env, args, *, native=True):
    source = (ROOT / "ops" / "install-native.sh").read_text(encoding="utf-8")
    parse = source[source.index('\nEXTRACTOR=""\nEXTRACTOR_URL=""\n'):source.index("# >>> unattended mode >>>")]
    get_env = next(line for line in source.splitlines() if line.startswith("get_env() {"))
    stage = _stage("install-native.sh", "# ── 4b. daemon engine", "# ── 4c. create volumes")
    stage = stage.replace(next(line for line in stage.splitlines() if line.startswith("engine_helper()")), "")
    stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
            'case "$1" in detect) echo rust ;; prepare) echo /fixture/engine.yml ;; esac; }\n')
    words = " ".join(f"'{arg}'" for arg in args)
    body = (f"set -- {words}\n" + parse
            + f"env_file='{shell.path(env)}'\nENV_BEGIN='{MANAGED_BEGIN}'\nENV_END='{MANAGED_END}'\n"
            # The restored extractor is checked by the real check, which the
            # recorded-choices tests cover; here it is a recorded sidecar.
            + "check_extractor_args() { :; }\n"
            + _block("a bank on this computer") + _block("recorded choices") + 'echo "REPLAYED:NO_TOKEN=${NO_TOKEN}"\n'
            + _block("engine flag") + get_env + "\n" + stub + stage
            # The managed block this run writes is what the next run replays.
            + "CLIENT_LIST=codex\nWRITER_ID=codex\nBANK_LOCATION=local\n"
            + _block("extractor env") + _block("managed configuration") + 'echo "PASSED-4B"\n')
    # A run refused while its arguments are read never reaches a native step.
    extra = {"PSEUDOLIFE_NATIVE_TEST_BINARY": str(require_native_binary())} if native else {}
    proc = shell.run(body, strict="set -euo pipefail", extra_env=extra)
    return proc, proc.stdout + proc.stderr


@pytest.mark.parametrize("args,token,expected", [
    ([], False, "refused"), (["--no-token=0"], False, "cleared"), (["--no-token"], False, "refused"),
    (["--no-token=0"], True, "cleared"),
    (["--no-token", "--no-token=0"], False, "contradiction"), (["--no-token=1"], False, "valued"),
], ids=["recorded-replays", "recorded-cleared", "explicit-no-token", "token-set-and-cleared", "both-flags",
        "unknown-value"])
def test_a_recorded_no_token_is_cleared_only_by_no_token_0(tmp_path, args, token, expected):
    variants = _bash_variants()
    if not variants:
        pytest.skip("Bash unavailable")
    env = tmp_path / ".env"
    # token-set-and-cleared is #1983's repro: a token set in ops/.env after
    # the opt-out was recorded, then the refusal's own fix ("set
    # PSEUDOLIFE_MCP_TOKEN in ops/.env and rerun with --no-token=0").
    env.write_text("POSTGRES_PASSWORD=fixture-only\n" + ("PSEUDOLIFE_MCP_TOKEN=fixture-token\n" if token else "")
                   + "\n".join([MANAGED_BEGIN, *(f"{key}={value}" for key, value in NO_TOKEN_RECORD.items()),
                                MANAGED_END]) + "\n", encoding="utf-8")
    shell = _Shell(variants[0], tmp_path)
    parse_time = expected in ("contradiction", "valued")
    proc, output = _rerun_through_stage_4b(shell, env, args, native=not parse_time)
    prepared = [call for call in shell.logged() if "prepare" in call]
    assert "fixture-token" not in output, output
    if parse_time:
        # Refused while the arguments are read: nothing is replayed or pulled.
        assert proc.returncode == 2, output
        assert "REPLAYED:" not in output and prepared == [], output
        assert "--no-token=0" in output and "Nothing was changed" in output, output
        return
    if expected == "refused":
        # The near miss: with no clearing flag the recorded choice still
        # replays, and the refusal names the flag that clears it.
        assert proc.returncode == 2, output
        assert "REPLAYED:NO_TOKEN=1" in output, output
        assert "rerun with --no-token=0 --transport shim" in output, output
        assert "rerun without --no-token" not in output, output
        assert prepared == [] and "PASSED-4B" not in output, output
        assert "PSEUDOLIFE_INSTALL_NO_TOKEN=1" in env.read_text(encoding="utf-8")
        return
    assert proc.returncode == 0, output
    assert "REPLAYED:NO_TOKEN=" + "\n" in output.replace("\r", ""), output
    assert "PASSED-4B" in output and len(prepared) == 1, output
    # The clear is recorded, so the next run with no flags mints too.
    assert "PSEUDOLIFE_INSTALL_NO_TOKEN=0" in env.read_text(encoding="utf-8")
    again, again_output = _rerun_through_stage_4b(shell, env, [])
    assert again.returncode == 0, again_output
    assert "REPLAYED:NO_TOKEN=" + "\n" in again_output.replace("\r", ""), again_output
    assert "PASSED-4B" in again_output, again_output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("clear", [True, False], ids=["clear-refused", "no-flag"])
def test_a_client_only_install_refuses_the_no_token_clear(tmp_path, script, clear):
    # A client-only install neither replays nor writes the local daemon's
    # choices, so clearing --no-token there would do nothing: it is refused
    # with the other local-daemon flags. The near miss: the same install
    # without it goes on.
    remote = "http://pl.example.invalid:8765"
    block = _stage(script, "# >>> client-only mode >>>", "# <<< client-only mode <<<")
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        proc = ps.run("function Invoke-Fixture { param([switch]$NoToken)\n"
                      f"$PairingCode = ''\n$DaemonUrl = '{remote}'\n$ReadToken = [switch]$false\n"
                      "$ClientOnly = [switch]$false\n$TokenFile = ''\n$Extractor = ''\n$Model = ''\n"
                      "$ShimPort = 0\n$Transport = 'shim'\n$TestLogin = [switch]$false\n"
                      + block + "\nWrite-Output \"CLIENT_ONLY=$([bool]$ClientOnly)\"\n}\n"
                      + ("Invoke-Fixture -NoToken:$false\n" if clear else "Invoke-Fixture\n"))
        output, flag = _output(proc), "-NoToken:$false"
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(f"DAEMON_URL='{remote}'\nCLIENT_ONLY=''\nREAD_TOKEN=''\nTOKEN_FILE=''\nEXTRACTOR=''\n"
                         "MODEL=''\nSHIM_PORT=0\nNO_TOKEN=''\nTRANSPORT=shim\n"
                         f"NO_TOKEN_CLEARED='{'1' if clear else ''}'\n" + block
                         + "\nprintf 'CLIENT_ONLY=%s\\n' \"$CLIENT_ONLY\"\n")
        output, flag = proc.stdout + proc.stderr, "--no-token=0"
    if clear:
        assert proc.returncode == 2, output
        assert "do not apply" in output and flag in output, output
    else:
        assert proc.returncode == 0, output
        assert "CLIENT_ONLY=" in output and "do not apply" not in output, output
