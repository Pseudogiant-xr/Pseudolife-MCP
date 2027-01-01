"""Installer reruns in the native installers (ops/install-native.*): recorded
choices, the managed block, the deployment record and the Compose step, with
disposable state, and the native state steps (`pseudolife-mcp installer
state`) the installers run for them, against a fixture checkout, git and
docker.
"""
import json
import os
import subprocess
import sys

import pytest

from tests.native_client_stub import HELPER_PS, HELPER_SH
from tests.installer_fragments import _bash_variants
from tests.native_helper_standin import require_native_binary
from tests.test_installer_client_only_native import ROOT, _Shell, _block
from tests.test_installer_client_only_ps_native import _PowerShell, _output, _q

BEGIN = "# >>> pseudolife-mcp install (managed block — installer rewrites between markers) >>>"


END = "# <<< pseudolife-mcp install <<<"


def managed(**values):
    return "\n".join([BEGIN, *(key + "=" + value for key, value in values.items()), END]) + "\n"


def _native_env():
    """The recorded-choices block reads ops/.env through the native state
    step, which the sliced block's stand-in sends to the built client."""
    return {"PSEUDOLIFE_NATIVE_TEST_BINARY": str(require_native_binary())}


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_managed_block_rewrite_is_quiet_and_keeps_timestamp_on_rerun(tmp_path, script):
    env = tmp_path / ".env"
    env.write_text("POSTGRES_PASSWORD=fixture-only\n", encoding="utf-8")
    common = {"EXTRACTOR": "sidecar", "MODEL": "", "EXTRACTOR_URL": "", "CLIENT": "codex", "SHIM_PORT": "8082",
              "INSTRUCTIONS": "skip", "CODEX_HOOKS": "skip", "CLAUDE_PLUGIN": "skip", "CLAUDE_LEGACY_HOOKS": "keep",
              "TRANSPORT": "shim", "NO_TOKEN": "1"}
    native = _native_env()
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        prefix = HELPER_PS + f"$envFile='{_q(env)}'\n$EnvBegin='{BEGIN}'\n$EnvEnd='{END}'\n"
        names = {"EXTRACTOR": "Extractor", "MODEL": "Model", "EXTRACTOR_URL": "ExtractorUrl", "CLIENT": "Client",
                 "SHIM_PORT": "ShimPort", "INSTRUCTIONS": "Instructions", "CODEX_HOOKS": "CodexHooks",
                 "CLAUDE_PLUGIN": "ClaudePlugin", "CLAUDE_LEGACY_HOOKS": "ClaudeLegacyHooks", "TRANSPORT": "Transport", "NO_TOKEN": "NoToken"}
        prefix += "".join(f"${names[key]}='{value}'\n" for key, value in common.items())
        prefix += "$ClientOnly=$false\n$DaemonUrl=''\n$script:BankLocation='local'\n$clientList='codex'\n$writerId='codex'\n"
        body = prefix + block(script, "recorded choices") + block(script, "extractor env") + block(script, "managed configuration")
        first = ps.run(body, extra_env=native)
        stamp, before = env.stat().st_mtime_ns, env.read_bytes()
        second = ps.run(body, extra_env=native)
        outputs = _output(first), _output(second)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        prefix = HELPER_SH + f"env_file='{shell.path(env)}'\nENV_BEGIN='{BEGIN}'\nENV_END='{END}'\n"
        prefix += "".join(f"{key}='{value}'\n" for key, value in common.items())
        prefix += "CLIENT_ONLY=''\nDAEMON_URL=''\nEXPLICIT_ARGS=''\nCLIENT_LIST=codex\nWRITER_ID=codex\nBANK_LOCATION=local\nCLAUDE_MD=''\ncheck_extractor_args() { :; }\n"
        body = prefix + block(script, "recorded choices") + _block("extractor env") + block(script, "managed configuration")
        first = shell.run(body, extra_env=native)
        stamp, before = env.stat().st_mtime_ns, env.read_bytes()
        second = shell.run(body, extra_env=native)
        outputs = first.stdout + first.stderr, second.stdout + second.stderr
    assert first.returncode == second.returncode == 0, outputs
    assert "Managed configuration unchanged" in outputs[1]
    assert env.stat().st_mtime_ns == stamp and env.read_bytes() == before
    assert "fixture-only" not in " ".join(outputs)


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_explicit_auto_port_overrides_a_recorded_custom_port(tmp_path, script):
    env = tmp_path / ".env"
    env.write_text(managed(PSEUDOLIFE_INSTALL_EXTRACTOR="openai-only", PSEUDOLIFE_INSTALL_MODEL="gpt-future",
                            PSEUDOLIFE_INSTALL_SHIM_PORT="8099"), encoding="utf-8")
    native = _native_env()
    if script.endswith(".ps1"):
        body = (HELPER_PS + "function Invoke-Fixture { param([int]$ShimPort)\n"
                f"$envFile='{_q(env)}'\n$ClientOnly=$false\n$DaemonUrl=''\n$Extractor=''\n"
                "$Model=''\n$ExtractorUrl=''\n$Client=''\nfunction Assert-ExtractorArgs { }\n"
                + block(script, "recorded choices") + '\n"PORT=$ShimPort"\n}\nInvoke-Fixture -ShimPort 0\n')
        proc = _PowerShell(tmp_path).run(body, extra_env=native)
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(HELPER_SH + f"env_file='{shell.path(env)}'\nCLIENT_ONLY=''\nDAEMON_URL=''\nEXTRACTOR=''\n"
                         "MODEL=''\nEXTRACTOR_URL=''\nCLIENT=''\nSHIM_PORT=0\nEXPLICIT_ARGS=' --shim-port '\n"
                         "check_extractor_args() { :; }\n" + block(script, "recorded choices") + '\necho "PORT=$SHIM_PORT"\n',
                         extra_env=native)
        output = proc.stdout + proc.stderr
    assert proc.returncode == 0, output
    assert "PORT=0" in output


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("client", ["gemini", "generic"])
def test_resolved_instruction_choice_and_custom_target_survive_a_rerun(tmp_path, script, client):
    # The built native client answers the state steps (choices, plan,
    # started, record) against a fixture checkout, git and docker.
    world = _World(tmp_path)
    repo, env = world.repo, world.env_file
    (repo / "examples").mkdir()
    (repo / "examples/CLAUDE.memory.md").write_text("pseudolife-memory\n", encoding="utf-8")
    env.write_text(managed(PSEUDOLIFE_INSTALL_EXTRACTOR="sidecar", PSEUDOLIFE_INSTALL_CLIENT=client,
                            PSEUDOLIFE_INSTALL_INSTRUCTIONS="auto"), encoding="utf-8")
    extra = {"FAKE_WORLD": str(world.file), "PSEUDOLIFE_NATIVE_TEST_BINARY": str(world.binary)}
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    target = tmp_path / "custom notes/AGENTS.md"
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        extra["PATH"] = str(world.bin)
        stage = source[source.index("# -- 10. standing"):source.index("# -- 11. wire")]
        invoke = block(script, "recorded choices").split("$script:installerRerun =", 1)[0]
        deployment = "--repo $repo --env-file $envFile --override $overrideFile"
        prefix = (HELPER_PS + f"$repo='{_q(repo)}'\n$envFile='{_q(env)}'\n$overrideFile='{_q(world.override)}'\n"
                  f"$clients=@('{client}')\n$Client='{client}'\n$Extractor='sidecar'\n$Model=''\n$ExtractorUrl=''\n$ShimPort=0\n"
                  "$ClientOnly=$false\n$DaemonUrl=''\n$instructionChoice='auto'\n$Instructions='auto'\n$AgentsFile=''\n$claudePluginInstalled=$false\n"
                  "$engineStateArgs=@()\n"
                  + invoke
                  # Stage 7's snapshot, without its compose up.
                  + f"$composeSnapshotJson = Invoke-InstallerState plan --snapshot {deployment} | "
                  f"Invoke-InstallerState started --expected-stdin {deployment}\n")
        first = ps.run(prefix + "$interactive=$true\n$script:installerRerun=$false\n"
                       + f"function Read-Host {{ '{'n' if client == 'gemini' else _q(target)}' }}\n"
                       + stage + block(script, "record successful deployment"), extra_env=extra)
        second = ps.run(prefix + "$interactive=$true\nfunction Assert-ExtractorArgs { }\n"
                        + block(script, "recorded choices") + "$instructionChoice=$Instructions\n"
                        + stage + block(script, "record successful deployment"), extra_env=extra)
        output = _output(first) + _output(second)
        default = ps.home / (".gemini/GEMINI.md" if client == "gemini" else "AGENTS.md")
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        world.install(shell.bin)  # ahead of the host's git on the harness PATH
        stage = source[source.index("# ── 10. standing"):source.index("# ── 11. wire")]
        invoke = block(script, "recorded choices").split('INSTALLER_RERUN=""', 1)[0]
        deployment = '--repo "$repo" --env-file "$env_file" --override "$override_file"'
        prefix = (HELPER_SH + f"repo='{shell.path(repo)}'\nenv_file='{shell.path(env)}'\noverride_file='{shell.path(world.override)}'\n"
                  f"CLIENTS={client}\nCLIENT={client}\nEXTRACTOR=sidecar\nMODEL=''\nEXTRACTOR_URL=''\nSHIM_PORT=0\n"
                  "CLIENT_ONLY=''\nDAEMON_URL=''\nEXPLICIT_ARGS=''\nINSTRUCTIONS=auto\ninstruction_choice=auto\nAGENTS_FILE=''\nCLAUDE_PLUGIN_INSTALLED=''\n"
                  + invoke
                  # Stage 7's snapshot, without its compose up.
                  + f'compose_snapshot_json="$(installer_state plan --snapshot {deployment} | '
                  f'installer_state started --expected-stdin {deployment})"\n')
        tty = "[() { if test \"${1:-}\" = -t; then return 0; fi; if test \"${1:-}\" = '!' && test \"${2:-}\" = -t; then return 1; fi; builtin [ \"$@\"; }\n"
        reply = "read() { yn=n; }\n" if client == "gemini" else f"read() {{ answer='{shell.path(target)}'; }}\n"
        first = shell.run(prefix + tty + "INSTALLER_UNATTENDED=''\nINSTALLER_RERUN=''\n" + reply
                          + stage + block(script, "record successful deployment"), extra_env=extra)
        second = shell.run(prefix + tty + "INSTALLER_UNATTENDED=''\ncheck_extractor_args() { :; }\n"
                           + block(script, "recorded choices") + 'instruction_choice="$INSTRUCTIONS"\n'
                           + stage + block(script, "record successful deployment"), extra_env=extra)
        output = first.stdout + first.stderr + second.stdout + second.stderr
        default = shell.home / (".gemini/GEMINI.md" if client == "gemini" else "AGENTS.md")
    assert first.returncode == second.returncode == 0, output
    assert not default.exists(), output
    # The first run's record kept the resolved choice for the second.
    recorded = env.read_text(encoding="utf-8")
    assert f"PSEUDOLIFE_INSTALL_INSTRUCTIONS_{client.upper()}=" in recorded, recorded
    if client == "generic":
        assert target.read_text(encoding="utf-8").count("pseudolife-memory") == 1


def block(script, name):
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    if name == "recorded choices":  # it asks whether the bank is here
        return _marked(source, "a bank on this computer") + _marked(source, name)
    return _marked(source, name)


def _marked(source, name):
    marker = f"# >>> {name} >>>\n"
    return source.split(marker, 1)[1].split(f"# <<< {name} <<<", 1)[0] if marker in source else ""


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("flag,variable,restored", [
    ("", "http://127.0.0.1:8765", True), ("", "http://localhost:8765", True), ("http://[::1]:8765", "", True),
    ("", "https://bank.example.com", False), ("https://bank.example.com", "http://127.0.0.1:8765", False),
    ("http://127.0.0.1:8765", "https://bank.example.com", True)])
def test_a_rerun_keeps_its_choices_when_the_environment_names_this_computers_bank(tmp_path, script, flag, variable, restored):
    """Claude Code hands on the address that the installer wrote into its settings."""
    env = tmp_path / ".env"
    env.write_text(managed(PSEUDOLIFE_INSTALL_EXTRACTOR="claude-only", PSEUDOLIFE_INSTALL_MODEL="haiku",
                           PSEUDOLIFE_INSTALL_CLIENT="codex"), encoding="utf-8")
    extra = {**_native_env(), "PSEUDOLIFE_MCP_DAEMON_URL": variable}
    if script.endswith(".ps1"):
        proc = _PowerShell(tmp_path).run(
            HELPER_PS + f"$envFile='{_q(env)}'\n$EnvBegin='{BEGIN}'\n$EnvEnd='{END}'\nfunction Assert-ExtractorArgs {{ }}\n"
            f"$ClientOnly=$false; $DaemonUrl='{flag}'; $Client=''; $Extractor=''; $Model=''; $ExtractorUrl=''; $ShimPort=0\n"
            + block(script, "recorded choices") + '\n"KEPT=$Extractor|$Model|$Client|"\n', extra_env=extra)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(
            HELPER_SH + f"env_file='{shell.path(env)}'\nENV_BEGIN='{BEGIN}'\nENV_END='{END}'\ncheck_extractor_args() {{ :; }}\n"
            f"CLIENT_ONLY='' DAEMON_URL='{flag}' CLIENT='' EXTRACTOR='' MODEL='' EXTRACTOR_URL='' SHIM_PORT=0 EXPLICIT_ARGS=''\n"
            + block(script, "recorded choices") + '\necho "KEPT=$EXTRACTOR|$MODEL|$CLIENT|"\n', extra_env=extra)
    assert proc.returncode == 0, _output(proc)
    assert ("KEPT=claude-only|haiku|codex|" if restored else "KEPT=|||") in proc.stdout, _output(proc)


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("marker,explicit", [(None, 0), ("claude", 0), ("codex", 1)])
def test_only_matching_managed_provenance_restores_a_requested_client(tmp_path, script, marker, explicit):
    env = tmp_path / ".env"
    values = {"PSEUDOLIFE_INSTALL_CLIENT": "codex"}
    if marker is not None:
        values["PSEUDOLIFE_INSTALL_CLIENT_REQUESTED"] = marker
    # A value outside the managed block cannot make an old detected choice explicit.
    env.write_text("PSEUDOLIFE_INSTALL_CLIENT_REQUESTED=codex\n" + managed(**values), encoding="utf-8")
    native = _native_env()
    if script.endswith(".ps1"):
        ps = _PowerShell(tmp_path)
        proc = ps.run(
            HELPER_PS + f"$envFile='{_q(env)}'\n$EnvBegin='{BEGIN}'\n$EnvEnd='{END}'\n"
            "$ClientOnly=$false; $DaemonUrl=''; $Client=''; $Extractor='sidecar'\n"
            + block(script, "recorded choices") + '\n"CLIENT=$Client EXPLICIT=$([int]$clientExplicit)"\n',
            extra_env=native,
        )
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        proc = shell.run(
            HELPER_SH + f"env_file='{shell.path(env)}'\nENV_BEGIN='{BEGIN}'\nENV_END='{END}'\n"
            "CLIENT_ONLY='' DAEMON_URL='' CLIENT='' CLIENT_EXPLICIT='' EXTRACTOR=sidecar EXPLICIT_ARGS=''\n"
            + block(script, "recorded choices") + '\necho "CLIENT=$CLIENT EXPLICIT=${CLIENT_EXPLICIT:-0}"\n',
            extra_env=native,
        )
    assert proc.returncode == 0, _output(proc)
    assert f"CLIENT=codex EXPLICIT={explicit}" in proc.stdout


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
def test_a_recorded_endpoint_is_reused_without_an_extractor_flag(tmp_path, script):
    env = tmp_path / ".env"
    content = (f"{BEGIN}\nPSEUDOLIFE_DREAM_BASE_URL=http://example.invalid:1234/v1\n"
               f"PSEUDOLIFE_DREAM_MODEL=fixture-model\nPSEUDOLIFE_DREAM_EXTRACTOR_MODE=primary\n{END}\n")
    env.write_text(content, encoding="utf-8")
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    native = _native_env()
    if script.endswith(".ps1"):
        stage = source[source.index("# -- 3. extractor choice"):source.index("$claudeShimMode =")]
        proc = _PowerShell(tmp_path).run(
            HELPER_PS + f"$envFile='{_q(env)}'\n$EnvBegin='{BEGIN}'\n$EnvEnd='{END}'\n"
            "$Extractor=''\n$Model=''\n$ExtractorUrl=''\n$Client=''\n$ShimPort=0\n"
            "$ClientOnly=$false\n$DaemonUrl=''\n$interactive=$false\n"
            "function Assert-ExtractorArgs { }\n" + block(script, "recorded choices") + stage
            + '\n"MODE=$Extractor|$Model|$ExtractorUrl"\n', extra_env=native)
        output = _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        stage = source[source.index("# ── 3. extractor choice"):source.index('claude_shim_mode="";')]
        proc = shell.run(HELPER_SH + f"env_file='{shell.path(env)}'\nENV_BEGIN='{BEGIN}'\nENV_END='{END}'\n"
                         "EXTRACTOR=''\nMODEL=''\nEXTRACTOR_URL=''\nCLIENT=''\nSHIM_PORT=0\n"
                         "CLIENT_ONLY=''\nDAEMON_URL=''\nEXPLICIT_ARGS=''\ncheck_extractor_args() { :; }\n"
                         + block(script, "recorded choices") + stage
                         + '\nprintf "MODE=%s|%s|%s\\n" "$EXTRACTOR" "$MODEL" "$EXTRACTOR_URL"\n', extra_env=native)
        output = proc.stdout + proc.stderr
    assert proc.returncode == 0, output
    assert "MODE=endpoint|fixture-model|http://example.invalid:1234/v1" in output
    assert "Choose " not in output
    assert env.read_text(encoding="utf-8") == content


# Stage 7 hands the stack's start to the native step (issue #2363), which
# keeps PostgreSQL out of the stack's up while a container exists; the
# step itself is tested in rust/shim/src/cli/installer/postgres_tests.rs.
POSTGRES_STEP_SH = (
    'eval "$(declare -f native_helper | sed \'1s/^native_helper /native_helper_standin /\')"\n'
    'native_helper() { if [ "$1" = postgres ]; then printf \'helper|%s\\n\' "$*" >>"$CALL_LOG";'
    ' return "${FAKE_POSTGRES_EXIT:-0}"; fi; native_helper_standin "$@"; }\n')
POSTGRES_STEP_PS = (
    "function Invoke-NativeHelper {\n"
    "    Add-Content -LiteralPath $env:CALL_LOG_PS -Value ('helper|' + (@($args) -join ' '))\n"
    "    $global:LASTEXITCODE = [int]($env:FAKE_POSTGRES_EXIT ?? '0')\n"
    "}\n")


@pytest.mark.parametrize("script", ["install-native.sh", "install-native.ps1"])
@pytest.mark.parametrize("plan", ["unchanged", "start", "build"])
@pytest.mark.parametrize("fails", [False, True], ids=["ok", "refused"])
def test_compose_runs_only_the_needed_step(tmp_path, script, plan, fails):
    # In a mode without the local extractor; with it, its model comes first
    # (tests/test_installer_engine_native.py).
    source = (ROOT / "ops" / script).read_text(encoding="utf-8")
    extra = {"FAKE_POSTGRES_EXIT": "1" if fails else "0"}
    if script.endswith(".ps1"):
        stage = source[source.index("# -- 7. bring the stack up"):source.index("# -- 8b. Claude Code plugin")]
        ps = _PowerShell(tmp_path)
        extra["CALL_LOG_PS"] = str(ps.calls)
        proc = ps.run("$ClientOnly=$false\n$envFile='fixture.env'\n$composeFile='fixture.yml'\n$overrideFile='missing.yml'\n"
                      "$repo='fixture-repo'\n"
                      + f"function Invoke-InstallerState {{ '{{\"action\":\"{plan}\"}}' }}\n" + ps.stub_function("docker")
                      + "function Test-ExtractorDisablesSidecar { $true }\n"
                      + POSTGRES_STEP_PS + stage, extra_env=extra)
        calls, output = ps.logged(), _output(proc)
    else:
        variants = _bash_variants()
        if not variants:
            pytest.skip("Bash unavailable")
        shell = _Shell(variants[0], tmp_path)
        stage = source[source.index("# ── 7. bring the stack up"):source.index("# ── 8b. Claude Code plugin")]
        proc = shell.run(HELPER_SH + POSTGRES_STEP_SH
                         + "CLIENT_ONLY=''\nenv_file=fixture.env\ncompose_file=fixture.yml\noverride_file=missing.yml\n"
                         + "extractor_disables_sidecar() { return 0; }\n"
                         + f"installer_state() {{ echo '{{\"action\":\"{plan}\"}}'; }}\n" + stage, extra_env=extra)
        calls, output = shell.logged(), proc.stdout + proc.stderr
    # The shell itself never runs docker compose here: the native step does.
    assert not [call for call in calls if call.startswith("docker|")], calls
    steps = [call for call in calls if call.startswith("helper|postgres ")]
    if plan == "unchanged":
        assert proc.returncode == 0, output
        assert not steps
        assert "unchanged" in output.lower()
        return
    [step] = steps
    assert f"--plan {plan} " in step, step
    assert "--repo " in step and "--env-file fixture.env" in step and "--override missing.yml" in step, step
    if fails:
        # A refusal stops the installer before the success record.
        assert proc.returncode != 0, output
    else:
        assert proc.returncode == 0, output


# -- a fixture git and docker for the native state steps ---------------------
# `pseudolife-mcp installer state plan|started|record` read the checkout with
# git and the stack with docker, each found on PATH. These answer from a JSON
# world file a test can change between steps; any other call fails.

_FAKE_WORLD = r'''
import json, os, sys
world = json.loads(open(os.environ["FAKE_WORLD"], encoding="utf-8").read())
args = sys.argv[1:]
with open(os.environ["FAKE_WORLD"] + ".calls", "a", encoding="utf-8") as log:
    log.write(PROGRAM + "|" + " ".join(args) + "\n")
def out(text):
    sys.stdout.write(text)
    sys.exit(0)
if PROGRAM == "git":
    if "rev-parse" in args:
        out(world["head"] + "\n")
    if "diff" in args:
        out("")
    if "ls-files" in args:
        out(world.get("extra", ""))
    sys.exit("fake git: unexpected call")
if args[:1] == ["compose"]:
    if "--hash" in args:
        out("".join(f"{name} {value}\n" for name, value in world["hashes"].items()))
    if "--format" in args:
        out(json.dumps(world["config"]))
if args[:2] == ["ps", "-a"]:
    out("\n".join(c["Id"] for c in world["inventory"]))
if args[:1] == ["inspect"]:
    out(json.dumps(world["inventory"]))
sys.exit("fake docker: unexpected call " + " ".join(args))
'''


class _World:
    """A disposable checkout and env file, and the git and docker the native
    state steps find on PATH, answering from ``self.world``."""

    def __init__(self, tmp_path):
        from tests.test_installer_existing_upgrade_native import _fixture_env
        self.binary = require_native_binary()
        self.repo = tmp_path / "checkout"
        (self.repo / "ops").mkdir(parents=True)
        self.env_file = self.repo / "ops" / ".env"
        self.override = self.repo / "absent.yml"
        self.bin = tmp_path / "world-bin"
        self.bin.mkdir()
        self.file = tmp_path / "world.json"
        self.scripts = {}
        for name in ("git", "docker"):
            # Each program's own script, so the fake knows which it is.
            self.scripts[name] = tmp_path / f"fake_{name}.py"
            self.scripts[name].write_text(f"PROGRAM = {name!r}\n" + _FAKE_WORLD, encoding="utf-8")
        self.install(self.bin)
        self.env = _fixture_env(tmp_path / "env")
        self.env.update(PATH=str(self.bin), FAKE_WORLD=str(self.file))
        self.world = {
            "head": "fixture-head", "extra": "",
            "config": {"services": {"daemon": {"container_name": "pseudolife-mcp-daemon"}}},
            "hashes": {"daemon": "fixture-config-hash"},
            "inventory": [{"Id": "fixture-id", "Name": "/pseudolife-mcp-daemon", "Image": "fixture-image",
                           "State": {"Running": True},
                           "Config": {"Labels": {"com.docker.compose.project": "pseudolife-mcp",
                                                 "com.docker.compose.service": "daemon",
                                                 "com.docker.compose.config-hash": "fixture-config-hash"}}}],
        }
        self.save()

    def install(self, directory):
        """Launchers for the fake git and docker in ``directory``."""
        for name, script in self.scripts.items():
            if os.name == "nt":
                (directory / f"{name}.cmd").write_text(f'@"{sys.executable}" "{script}" %*\r\n', encoding="utf-8")
            else:
                launcher = directory / name
                launcher.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{script}" "$@"\n', encoding="utf-8")
                launcher.chmod(0o755)

    def save(self):
        self.file.write_text(json.dumps(self.world), encoding="utf-8")

    def calls(self):
        log = self.file.with_name(self.file.name + ".calls")
        return log.read_text(encoding="utf-8").splitlines() if log.exists() else []

    def state(self, action, *args, stdin=None, deployment=True, overlays=()):
        self.save()
        argv = [str(self.binary), "installer", "state", action, *args]
        if deployment:
            argv += ["--repo", str(self.repo), "--env-file", str(self.env_file), "--override", str(self.override)]
            for overlay in overlays:
                argv += ["--overlay", str(overlay)]
        return subprocess.run(argv, input=stdin, capture_output=True, text=True, encoding="utf-8", timeout=60,
                              env=self.env, check=False)

    def plan(self, **kwargs):
        proc = self.state("plan", **kwargs)
        assert proc.returncode == 0, proc.stderr
        return proc.stdout.strip()

    def planned(self):
        """Stage 7's snapshot: the plan, then what started."""
        plan = self.state("plan", "--snapshot")
        assert plan.returncode == 0, plan.stderr
        started = self.state("started", "--expected-stdin", stdin=plan.stdout)
        assert started.returncode == 0, started.stderr
        return started.stdout

    def record(self, snapshot=None):
        return self.state("record", "--expected-stdin", stdin=self.planned() if snapshot is None else snapshot)


@pytest.fixture
def world(tmp_path):
    world = _World(tmp_path)
    world.env_file.write_text(managed(PSEUDOLIFE_INSTALL_EXTRACTOR="sidecar"), encoding="utf-8")
    return world


def test_managed_writes_keep_existing_secrets_private(world):
    world.env_file.write_text("POSTGRES_PASSWORD=fixture-only\n", encoding="utf-8")
    world.env_file.chmod(0o644)
    proc = world.state("write-env", "--env-file", str(world.env_file), deployment=False,
                       stdin=managed(PSEUDOLIFE_INSTALL_EXTRACTOR="sidecar"))
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == "changed\n"
    assert "POSTGRES_PASSWORD=fixture-only" in world.env_file.read_text(encoding="utf-8")
    if os.name != "nt":
        assert world.env_file.stat().st_mode & 0o077 == 0, oct(world.env_file.stat().st_mode)


def test_same_managed_values_do_not_rewrite_file_or_lose_deployment_record(world):
    body = managed(PSEUDOLIFE_INSTALL_EXTRACTOR="sidecar", PSEUDOLIFE_INSTALL_SOURCE_HASH="fixture-hash")
    world.env_file.write_text("# user settings\nPOSTGRES_PASSWORD=fixture-only\n" + body, encoding="utf-8")
    before, stamp = world.env_file.read_bytes(), world.env_file.stat().st_mtime_ns
    proc = world.state("write-env", "--env-file", str(world.env_file), deployment=False,
                       stdin=managed(PSEUDOLIFE_INSTALL_EXTRACTOR="sidecar"))
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == "unchanged\n"
    assert world.env_file.read_bytes() == before and world.env_file.stat().st_mtime_ns == stamp


def _choices(world):
    proc = world.state("choices", "--env-file", str(world.env_file), deployment=False)
    assert proc.returncode == 0, proc.stderr
    return dict(line.split("=", 1) for line in proc.stdout.splitlines())


def test_custom_port_cli_family_comes_from_its_autostart_record(world):
    world.env_file.write_text(managed(PSEUDOLIFE_DREAM_BASE_URL="http://host.docker.internal:8099/v1",
                                      PSEUDOLIFE_DREAM_MODEL="extractor",
                                      PSEUDOLIFE_DREAM_FALLBACK_BASE_URL="http://pseudolife-extractor:8081/v1")
                              + "PSEUDOLIFE_CODEX_SHIM_PORT=8099\nPSEUDOLIFE_CODEX_SHIM_MODEL=gpt-future\n",
                              encoding="utf-8")
    selected = _choices(world)
    assert selected["EXTRACTOR"] == "openai-fallback"
    assert selected["MODEL"] == "gpt-future" and selected["SHIM_PORT"] == "8099"


def test_an_ambiguous_endpoint_does_not_become_a_cli_shim_by_port_number(world):
    world.env_file.write_text(managed(PSEUDOLIFE_DREAM_BASE_URL="http://host.docker.internal:8082/v1",
                                      PSEUDOLIFE_DREAM_MODEL="extractor"), encoding="utf-8")
    assert "EXTRACTOR" not in _choices(world)


def test_only_a_successfully_recorded_unchanged_deployment_skips_up(world):
    assert world.plan() == "build"
    recorded = world.record()
    assert recorded.returncode == 0, recorded.stderr
    before = world.env_file.read_bytes()
    assert world.plan() == "unchanged"
    assert world.env_file.read_bytes() == before
    # Only reads reached git and docker.
    assert not [call for call in world.calls()
                if call.startswith("docker|") and call.split("|", 1)[1].split()[0] not in ("compose", "ps", "inspect")]


@pytest.mark.parametrize("changed", ["configuration", "stopped", "image", "source", "missing"])
def test_near_miss_changes_restart_or_build_as_needed(world, changed):
    assert world.record().returncode == 0
    if changed == "configuration":
        world.world["config"]["services"]["daemon"]["environment"] = {"FIXTURE_SETTING": "changed"}
    elif changed == "stopped":
        world.world["inventory"][0]["State"]["Running"] = False
    elif changed == "image":
        world.world["inventory"][0]["Image"] = "different-image"
    elif changed == "source":
        world.world["head"] = "different-head"
    else:
        world.world["inventory"].clear()
    assert world.plan() == ("start" if changed in ("configuration", "stopped") else "build")


def test_foreign_labels_are_never_treated_as_an_unchanged_install(world):
    world.world["inventory"][0]["Config"]["Labels"]["com.docker.compose.project"] = "other-stack"
    proc = world.state("plan")
    assert proc.returncode == 1 and proc.stdout == ""
    assert "another Compose project" in proc.stderr


def test_an_inactive_sidecar_profile_does_not_force_a_rebuild(world):
    world.world["config"]["services"]["extractor"] = {"container_name": "pseudolife-mcp-extractor",
                                                      "profiles": ["disabled"]}
    assert world.record().returncode == 0
    assert world.plan() == "unchanged"


def test_source_edit_after_build_is_not_recorded_as_deployed(world):
    snapshot = world.planned()
    world.world["head"] = "edited-after-build"
    refused = world.record(snapshot)
    assert refused.returncode == 1 and "no success record has been saved" in refused.stderr
    assert world.plan() != "unchanged"


def test_compose_build_arguments_need_a_build_even_with_an_unchanged_checkout(world):
    world.world["config"]["services"]["daemon"]["build"] = {"context": ".", "args": {"MODEL_URL": "fixture-a"}}
    assert world.record().returncode == 0
    world.world["config"]["services"]["daemon"]["build"]["args"]["MODEL_URL"] = "fixture-b"
    assert world.plan() == "build"


def test_manually_recreated_container_config_is_reconciled_without_rebuilding(world):
    assert world.record().returncode == 0
    world.world["inventory"][0]["Config"]["Labels"]["com.docker.compose.config-hash"] = "manually-recreated-config"
    assert world.plan() == "start"


def test_a_token_only_change_recreates_the_daemon(world):
    # #1968 case 2's route: once the bearer is restored (set by hand or
    # minted), the rerun's stage 7 must recreate the Rust daemon with it, so
    # the daemon and its clients share that bearer.
    # The plan sees the token through the resolved Compose config.
    world.world["config"]["services"]["daemon"]["environment"] = {"PSEUDOLIFE_MCP_TOKEN": "old-bearer"}
    assert world.record().returncode == 0
    assert world.plan() == "unchanged"
    world.world["config"]["services"]["daemon"]["environment"]["PSEUDOLIFE_MCP_TOKEN"] = "new-bearer"
    assert world.plan() == "start"


def test_planner_checks_the_engine_overlays_it_was_given(world, tmp_path):
    overlay = tmp_path / "docker-compose.engine-installer.yml"
    assert world.plan(overlays=[overlay]) == "build"
    compose = [call.split("|", 1)[1].split() for call in world.calls() if call.startswith("docker|compose")]
    assert compose and all(argv[argv.index(str(overlay)) - 1] == "-f" for argv in compose), compose
