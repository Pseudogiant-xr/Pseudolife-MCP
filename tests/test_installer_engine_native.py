"""Docker-tier engine selection in the native installers (ops/install-native.*).

The daemon engine stage (4b), the bearer refusals of stages 4b and 5b, the
engine record after health, stage 7's engine overlays and the engine switch
after the install. The retired Python daemon's own blocks (a bank no daemon
runs, a stopped Python daemon, stage 7 keeping a running one) are
tests/test_installer_retired_daemon.py's. Each stage runs sliced, with the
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
from tests.test_installer_client_only_native import _Shell
from tests.test_installer_client_only_ps_native import _PowerShell, _output

# The daemon container's labels (rust/shim/src/cli/update/engine.rs).
ENGINE_LABEL = "org.pseudolife.engine"
ACTIVATION_LABEL = "org.pseudolife.activation"
RELEASE_LABEL = "org.pseudolife.release"
CHECKOUT_LABEL = "org.pseudolife.checkout"
MOVE_NEEDS_TOKEN = "moves to the Rust daemon after the install, and that move needs the token too"


# A bank volume with no daemon (installed none) is refused before the bearer
# check: test_installer_retired_daemon.py's engine stage tests.
@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("flag,installed,bank", [("", "none", False), ("", "rust-unaccepted", False),
                                                 ("rust", "none", False), ("", "rust", False),
                                                 ("", "python", True)],
                         ids=["default", "unfinished-rust", "explicit-rust", "rust-installed",
                              "python-installed"])
@pytest.mark.parametrize("transport", ["shim", "http"], ids=["no-token", "http-without-token"])
def test_a_bearer_the_install_cannot_mint_is_decided_before_anything_is_pulled(tmp_path, script, flag,
                                                                               installed, bank, transport):
    # Conductor round-4 delta: an install that will have no bearer token
    # (--no-token, or the http transport with none set: the engine flag block
    # leaves the bearer flag empty for both) gets none from stage 5b. Stage 4b
    # knows that before its prepare pulls the image and fills the models
    # volume. The Python daemon is retired (maintainer, 27 November 2026), so
    # no path falls back to it: a new install and a host still on Python
    # (which moves to Rust after the install) both refuse here, and neither
    # names a Python way out.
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
    # A host that moves after the install is told the move needs the token too.
    assert (MOVE_NEEDS_TOKEN in output) == (installed == "python"), output
    # The cause is the flag this install was given, never missing pip tooling
    # (#1609): the native client needs no pipx or pip.
    assert ("-NoToken" if script.endswith(".ps1") else "--no-token") in output, output
    if script.endswith(".ps1"):
        # A recorded opt-out is cleared only by an explicit -NoToken:$false,
        # printed literally (not PowerShell's expanded "False").
        assert "rerun with -NoToken:$false -Transport shim" in output, output
    assert "pipx" not in output and "pip-capable" not in output, output
    assert [call for call in calls if "prepare" in call] == []


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("token_state,compose,switch,expected", [
    ("minted", "rust", "", "rust"), ("present", "rust", "", "rust"), ("opted-out", "rust", "", "refused"),
    ("failed", "rust", "", "refused"), ("http", "rust", "", "refused"),
    ("minted", "python", "rust", "python"), ("failed", "python", "rust", "refused"),
])
def test_the_rust_engine_follows_the_token_the_install_produced(tmp_path, script, token_state, compose, switch,
                                                                expected):
    # Codex P1 (round 3): stage 4b predicted a bearer that stage 5b never
    # minted (a mint that fails), so the engine follows the token state stage
    # 5b recorded. No default falls back to Python any more: without a bearer
    # a Rust install, or the move of a Python host after the install, refuses.
    stage = (_stage(script, "# >>> bearer refusal ways >>>", "# <<< bearer refusal ways <<<")
             + _stage(script, "# >>> engine token >>>", "# <<< engine token <<<"))
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        proc = ps.run("function Step($text) { Write-Output \"STEP: $text\" }\n"
                      f"$composeEngine='{compose}'\n$switchEngine='{switch}'\n"
                      f"$engineFiles=@('C:\\fixture\\engine.yml')\n$tokenState='{token_state}'\n" + stage
                      + "Write-Output \"RESULT:$composeEngine|$($engineFiles -join ',')\"\n")
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run('step() { echo "STEP: $*"; }\n'
                         f"COMPOSE_ENGINE={compose}\nSWITCH_ENGINE='{switch}'\n"
                         f"engine_files=(/fixture/engine.yml)\nTOKEN_STATE='{token_state}'\n" + stage
                         + 'echo "RESULT:$COMPOSE_ENGINE|${engine_files[*]-}"\n')
        output = proc.stdout + proc.stderr
    assert "python after all" not in output, output
    if expected == "refused":
        assert proc.returncode == 2, output
        assert "needs its bearer token" in output and "Nothing was started" in output
        assert "--engine python" not in output and "-Engine python" not in output, output
        assert (MOVE_NEEDS_TOKEN in output) == (switch == "rust"), output
        return
    assert proc.returncode == 0, output
    result = next(line for line in output.splitlines() if line.startswith("RESULT:"))
    engine, files = result[len("RESULT:"):].split("|")
    assert engine == expected and files


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("installed,bank", [("python", True), ("rust", True)],
                         ids=["python-installed", "rust-installed"])
@pytest.mark.parametrize("token", ["set", "none"])
def test_a_host_still_on_python_moves_to_rust_after_the_install(tmp_path, script, installed, bank, token):
    # The Python daemon is retired: a host whose Python daemon runs is kept as
    # it is and moved to Rust after the install through pseudolife-mcp update
    # (which checks the bank first); an accepted Rust host stays. Without a
    # bearer to come the move is refused before anything is pulled, and the
    # refusal says the move needs it. (A bank no daemon runs is refused before
    # this: test_installer_retired_daemon.py.)
    ps = script.endswith(".ps1")
    to_come = token == "set"
    if ps:
        stage = _stage(script, "# -- 4b. daemon engine", "# -- 4c. create volumes")
        definition = stage[stage.index("function Invoke-EngineHelper"):stage.index("$installedEngine =")]
        stage = stage.replace(definition, "")
        shell = _PowerShell(tmp_path)
        stub = ("function Invoke-EngineHelper {\n"
                f"    Add-Content -LiteralPath '{shell.calls}' -Value ('helper|' + (@($args) -join ' '))\n"
                "    $global:LASTEXITCODE = 0\n"
                f"    if ($args[0] -eq 'detect') {{ return '{installed}' }}\n"
                "    if ($args[0] -eq 'prepare') { return 'C:\\fixture\\engine.yml' }\n}\n"
                "function Get-EnvValue($name) { return $null }\n")
        proc = shell.run(f"$ClientOnly=$false\n$Engine=''\n$rustBearer=${str(to_come).lower()}\n"
                         "$Transport='shim'\n"
                         "$env:PSEUDOLIFE_MCP_TOKEN=$null\n$env:PSEUDOLIFE_MCP_TOKENS=$null\n"
                         f"$bankExisted=${str(bank).lower()}\n" + stub + stage
                         + "Write-Output \"RESULT:$composeEngine|$switchEngine\"\n")
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        stage = _stage(script, "# ── 4b. daemon engine", "# ── 4c. create volumes")
        definition = next(line for line in stage.splitlines() if line.startswith("engine_helper()"))
        stage = stage.replace(definition, "")
        shell = _Shell(variants[0], tmp_path)
        stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
                f'case "$1" in detect) echo {installed} ;; prepare) echo /fixture/engine.yml ;; esac; }}\n'
                'step() { echo "STEP: $*"; }\nget_env() { :; }\n')
        proc = shell.run(f"CLIENT_ONLY=''\nENGINE=''\nRUST_BEARER='{'1' if to_come else ''}'\n"
                         f"TRANSPORT={'shim' if to_come else 'http'}\nBANK_EXISTED='{'1' if bank else ''}'\n"
                         "unset PSEUDOLIFE_MCP_TOKEN PSEUDOLIFE_MCP_TOKENS\n" + stub + stage
                         + 'echo "RESULT:$COMPOSE_ENGINE|$SWITCH_ENGINE"\n')
        output = proc.stdout + proc.stderr
    moves = installed != "rust"
    if to_come:
        assert proc.returncode == 0, output
        assert (f"RESULT:{'python|rust' if moves else 'rust|'}" in output), output
        assert ("switching to rust after the install" in output) == moves, output
        return
    assert proc.returncode == 2, output
    assert "needs its bearer token" in output and "Nothing was pulled or started" in output, output
    assert "--engine python" not in output and "-Engine python" not in output, output
    assert (MOVE_NEEDS_TOKEN in output) == moves, output
    assert [call for call in shell.logged() if "prepare" in call] == []


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("switch", ["rust", ""])
@pytest.mark.parametrize("token_state", ["http", "failed"])
def test_stage_5b_tells_a_python_host_the_move_needs_the_token(tmp_path, script, switch, token_state):
    ways = ("# >>> bearer refusal ways >>>", "# <<< bearer refusal ways <<<")
    stage = _stage(script, *ways) + _stage(script, "# >>> engine token >>>", "# <<< engine token <<<")
    compose = "python" if switch else "rust"
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        proc = ps.run("function Step($text) { Write-Output \"STEP: $text\" }\n"
                      f"$switchEngine='{switch}'\n$composeEngine='{compose}'\n"
                      f"$engineFiles=@('C:\\fixture\\engine.yml')\n$tokenState='{token_state}'\n" + stage
                      + "Write-Output \"RESULT:$composeEngine\"\n")
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run('step() { echo "STEP: $*"; }\n'
                         f"SWITCH_ENGINE='{switch}'\nCOMPOSE_ENGINE={compose}\n"
                         f"engine_files=(/fixture/engine.yml)\nTOKEN_STATE='{token_state}'\n" + stage
                         + 'echo "RESULT:$COMPOSE_ENGINE"\n')
        output = proc.stdout + proc.stderr
    assert proc.returncode == 2, output
    assert "needs its bearer token" in output and "Nothing was started" in output, output
    assert "--engine python" not in output and "-Engine python" not in output, output
    assert (MOVE_NEEDS_TOKEN in output) == (switch == "rust"), output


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


def _fake_docker(tmp_path, labels, calls):
    """A docker program for the native engine step: `inspect -f {{json
    .Config.Labels}}` answers with the daemon container's labels, any
    `inspect` says there is no such container when ``labels`` is ``None``, and
    anything else fails. Every call is logged to ``calls`` as ``docker|<args>``."""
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
def test_a_refused_engine_record_stops_the_install(tmp_path, script):
    proc, calls, output = _record_stage(tmp_path, script, "", "rust", helper_exit=1)
    assert proc.returncode == 1, output
    assert "RESULT:done" not in output
    assert [call for call in calls if call.startswith("helper|")] == ["helper|accept"]


# The rows test_installer_retired_daemon.py's engine stage tests leave out: an
# explicit --engine rust, a checkout-mode Rust daemon, this checkout's own
# unfinished Rust install, and what each step line says.
@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("installed,flag,bank,compose_engine,switch", [
    ("none", "rust", "", "rust", ""),
    ("python", "rust", "1", "python", "rust"),
    ("rust", "rust", "1", "rust", ""),
    ("rust-checkout", "", "1", "rust-checkout", ""),
    ("rust-unaccepted", "", "1", "rust", ""),
])
def test_engine_stage_keeps_the_installed_engine_and_defers_a_switch(tmp_path, script, installed, flag, bank,
                                                                     compose_engine, switch):
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 4b. daemon engine", "# -- 4c. create volumes")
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
                      + "Write-Output \"RESULT:$composeEngine|$switchEngine|$($engineFiles -join ',')\"\n")
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        stage = _stage(script, "# ── 4b. daemon engine", "# ── 4c. create volumes")
        definition = next(line for line in stage.splitlines() if line.startswith("engine_helper()"))
        shell = _Shell(variants[0], tmp_path)
        stub = ('engine_helper() { printf "helper|%s\\n" "$*" >>"$CALL_LOG"; '
                f'case "$1" in detect) echo {installed} ;; prepare) [ "$5" = python ] || echo /fixture/engine.yml ;; esac; }}\n')
        proc = shell.run(f"CLIENT_ONLY=''\nENGINE='{flag}'\nRUST_BEARER=1\nBANK_EXISTED='{bank}'\n"
                         "PSEUDOLIFE_MCP_TOKEN=fixture-bearer\n" + stub
                         + stage.replace(definition, "")
                         + 'echo "RESULT:$COMPOSE_ENGINE|$SWITCH_ENGINE|${engine_files[*]-}"\n')
        calls, output = shell.logged(), proc.stdout + proc.stderr
    assert proc.returncode == 0, output
    result = next(line for line in output.splitlines() if line.startswith("RESULT:"))
    engine, switched, files = result[len("RESULT:"):].split("|")
    assert (engine, switched) == (compose_engine, switch)
    assert bool(files) == (compose_engine != "python")
    # The engine prepared is the one composed, with the checkout it runs from.
    [prepare] = [call for call in calls if call.startswith("helper|prepare")]
    assert prepare.split("--engine ", 1)[1].split()[0] == compose_engine, prepare
    assert "--repo " in prepare and "--default" not in prepare, prepare
    shown = compose_engine.removesuffix("-checkout")
    if switch:
        assert f"Daemon engine: {shown} for now; switching to {switch} after the install" in output, output
    elif installed in ("none", "rust-unaccepted"):
        assert f"Daemon engine: {shown}" in output and "unchanged" not in output, output
    else:
        assert f"Daemon engine unchanged: {shown}" in output, output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_compose_and_planner_carry_the_engine_overlays(tmp_path, script):
    if script.endswith(".ps1"):
        stage = _stage(script, "# -- 7. bring the stack up", "# -- 8b. Claude Code plugin")
        ps = _PowerShell(tmp_path)
        state = (f"function Invoke-InstallerState {{ Add-Content -LiteralPath '{ps.calls}' -Value ('state|' + (@($args) -join ' ')); "
                 "'{\"action\":\"start\"}' }\n")
        proc = ps.run("$ClientOnly=$false\n$composeEngine='rust'\n$envFile='fixture.env'\n$composeFile='fixture.yml'\n"
                      "$overrideFile='missing.yml'\n$engineFiles=@('C:\\fixture\\engine.yml')\n"
                      + state + ps.stub_function("docker") + stage)
        calls, output, overlay = ps.logged(), _output(proc), "C:\\fixture\\engine.yml"
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        stage = _stage(script, "# ── 7. bring the stack up", "# ── 8b. Claude Code plugin")
        proc = shell.run("CLIENT_ONLY=''\nCOMPOSE_ENGINE=rust\nenv_file=fixture.env\ncompose_file=fixture.yml\n"
                         "override_file=missing.yml\nengine_files=(/fixture/engine.yml)\n"
                         'installer_state() { printf "state|%s\\n" "$*" >>"$CALL_LOG"; echo \'{"action":"start"}\'; }\n'
                         + stage)
        calls, output, overlay = shell.logged(), proc.stdout + proc.stderr, "/fixture/engine.yml"
    assert proc.returncode == 0, output
    [up_call] = [call for call in calls if " up " in call]
    assert f"-f {overlay}" in up_call
    planner = [call for call in calls if call.startswith("state|")]
    assert len(planner) == 2 and all(f"--overlay {overlay}" in call for call in planner)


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
    assert f"{flag} is retired" in output and "Nothing was changed" in output, output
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
    assert (" curl " in probe) == (engine == "rust"), output
    assert (" python " in probe) == (engine == "python"), output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("version", ["0.22.1", ""])
def test_the_delegated_switch_runs_update_with_stdin_closed(tmp_path, script, version):
    stage = _stage(script, "# >>> engine switch >>>", "# <<< engine switch <<<")
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        # A native program, as the real client is: `$null |` closes its stdin.
        fake_script = tmp_path / "fake_shim.py"
        fake_script.write_text("import sys\nread = sys.stdin.read()\n"
                               f"open({str(ps.calls)!r}, 'a').write('shim|' + ' '.join(sys.argv[1:]) + '|stdin=' + str(len(read)) + chr(10))\n")
        if os.name == "nt":
            fake = tmp_path / "fake_shim.cmd"
            fake.write_text(f'@"{sys.executable}" "{fake_script}" %*\r\n')
        else:
            fake = tmp_path / "fake_shim"
            fake.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{fake_script}" "$@"\n')
            fake.chmod(0o755)
        proc = ps.run(f"$switchEngine='rust'\n$installedEngine='python'\n"
                      f"function Install-ShimOnce {{ $true }}\n$script:shimInstallPath='{fake}'\n"
                      f"function global:Invoke-RestMethod {{ @{{ version = '{version}' }} }}\n" + stage,
                      stdin_text="y\n")
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        fake = tmp_path / "fake_shim.sh"
        fake.write_text('#!/bin/sh\nread -r answer || answer=EOF\nprintf "shim|%s|stdin=%s\\n" "$*" "$answer" >>"$CALL_LOG"\n')
        fake.chmod(0o755)
        proc = shell.run(f"SWITCH_ENGINE=rust\nINSTALLED_ENGINE=python\nrepo=/fixture/repo\n"
                         f"SHIM_OK=1\nSHIM_PATH='{shell.path(fake)}'\nensure_shim() {{ :; }}\n"
                         f"export FAKE_HEALTH='{{\"status\":\"ok\",\"version\":\"{version}\"}}'\n" + stage)
        calls, output = shell.logged(), proc.stdout + proc.stderr
    if not version:
        # Without a version, update would move to the newest release instead.
        assert proc.returncode == 1, output
        assert "could not be read" in output and not [c for c in calls if c.startswith("shim|")]
        return
    assert proc.returncode == 0, output
    [call] = [c for c in calls if c.startswith("shim|")]
    assert "update --engine rust --daemon-only --tag 0.22.1" in call
    assert call.endswith("stdin=EOF") or call.endswith("stdin=0"), call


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

def _engine_step(tmp_path, binary, labels, *args, repo=None):
    from tests.test_installer_existing_upgrade_native import _fixture_env
    calls = tmp_path / "docker-calls.txt"
    env = _fixture_env(tmp_path / "env")
    env.update(PSEUDOLIFE_DOCKER=_fake_docker(tmp_path, labels, calls),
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
    assert f"pseudolife-mcp update --checkout {repo}" in proc.stderr and "Nothing was started" in proc.stderr
    assert calls == []


def test_an_unreleased_checkout_is_refused_before_anything_is_pulled(tmp_path):
    binary = require_native_binary()
    repo = _fixture_repo(tmp_path, "0.23.0.dev1")
    proc, calls = _engine_step(tmp_path, binary, None, "prepare", "--engine", "rust", repo=repo)
    assert proc.returncode == 1, proc.stderr
    assert "check out a release tag" in proc.stderr and "Nothing was started" in proc.stderr, proc.stderr
    assert calls and all(call.startswith("docker|inspect") for call in calls), calls
    assert not (tmp_path / "data" / "update-engine" / "docker-compose.engine-installer.yml").exists()
