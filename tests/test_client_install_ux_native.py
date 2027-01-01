"""The native installer (ops/install-native.*, which ops/install.* runs): the
installer UX guards whose wording the native client changed, and runs of the
installer's stages.

tests/test_client_install_ux.py holds the guards that read the same text in
the native installer as they did in the Python-client one.
"""

import json
import os
import re
import shlex
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.test_installer_client_only_native import _Shell, _stub
from tests.test_installer_client_only_ps_native import _PowerShell, _q
from tests.installer_fragments import _bash_variants, cannot_check, needs_you
from tests.test_installer_reruns_native import BEGIN, END, managed


ROOT = Path(__file__).resolve().parents[1]


def _read(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def _marker_block(text: str, name: str) -> list[str]:
    """Lines strictly between ``# >>> <name> >>>`` and ``# <<< <name> <<<``."""
    lines = text.splitlines()
    return lines[lines.index(f"# >>> {name} >>>") + 1:
                 lines.index(f"# <<< {name} <<<")]


def _heredoc_payload(block: list[str]) -> list[str]:
    """The literal payload inside a marker block: a bash quoted heredoc
    (``cat <<'TAG'`` ... ``TAG``) or a PowerShell literal here-string
    (``@'`` ... ``'@``). Both terminators must sit at column 0."""
    for i, line in enumerate(block):
        stripped = line.strip()
        if stripped.endswith("@'"):
            term = "'@"
        elif "<<'" in stripped:
            term = stripped.split("<<'", 1)[1].split("'", 1)[0]
        else:
            continue
        for j in range(i + 1, len(block)):
            if block[j].rstrip() == term:
                return block[i + 1:j]
    raise AssertionError("no heredoc/here-string payload in marker block")


def test_installers_wire_codex_via_shim_by_default() -> None:
    """Shim transport applies to BOTH clients (2026-07-19): a Codex session
    spawns its own shim process and gets tier-1 per-session identity instead
    of inheriting the Claude hook's machine-scoped tier-3 pointer
    (configuration.md#session-identity, cross-client paragraph). The HTTP
    one-liner stays for --transport http and as the fallback when the
    native client cannot be installed."""
    ps = _read("ops/install-native.ps1")
    sh = _read("ops/install-native.sh")
    for text, stdio, http in (
        (ps, "codex mcp add pseudolife-memory", "codex mcp add pseudolife-memory --url"),
        (sh, "register_client codex shim-env pseudolife-memory", "register_client codex http pseudolife-memory --url"),
    ):
        assert any(stdio in line and "PSEUDOLIFE_MCP_NO_SPAWN=1" in line for line in text.splitlines())
        assert http in text


def test_hook_installers_wire_user_prompt_submit_for_both_clients() -> None:
    """Both clients get the per-turn memory-change note; Codex runs it after
    trust. The static line stays in both files only so re-runs can migrate
    it (test_installer_legacy_hooks.py runs the scripts)."""
    ps = _read("ops/install-hook.ps1")
    sh = _read("ops/install-hook-native.sh")
    for text in (ps, sh):
        assert "UserPromptSubmit" in text
        assert "pseudolife-mcp prompt-hook" in text
    # install-hook-native.sh's JSON edit is the native client's hook-settings step.
    assert '"$NATIVE_CLI" installer hook-settings install' in sh
    rust = _read("rust/shim/src/cli/installer/hook_settings.rs")
    assert 'add_group(prompt_groups, &prompt)' in rust and "UserPromptSubmit" in rust
    assert 'if ($Client -in "claude", "codex")' in ps


def test_installers_offer_dreamer_model_choice() -> None:
    """Claude-shim installs prompt for the dreamer model (2026-08-04): all
    current Anthropic tiers are offered, Opus is the recommended default
    (dreamer-choice-verdict.json; Opus 5.5 since 2026-09-29, on
    ladder-opus55-paired-verdict-threshold.json), and the choice reaches the
    autostart script instead of being hardcoded there."""
    ps = _read("ops/install-native.ps1")
    sh = _read("ops/install-native.sh")
    for text in (ps, sh):
        for model in ("claude-opus-5", "claude-opus-5-5", "claude-sonnet-5-5",
                      "claude-sonnet-5", "claude-haiku-5-5", "claude-haiku-4-5",
                      "claude-fable-5-1", "claude-fable-5"):
            assert model in text, f"missing model option: {model}"
    assert '"--model", $Model' in ps     # choice forwarded to autostart
    assert '--model "$MODEL"' in sh


def test_installer_env_block_covers_codex_modes() -> None:
    """openai-fallback / openai-only write the same env-triple shapes as the
    claude pair (fallback => auto + sidecar pair; only => primary), and the
    installer-managed override marker keeps recognizing files written by
    earlier installs (the '(sonnet-only)' and '(shim-only extractor)' texts)
    while writing the generalized marker."""
    ps = _read("ops/install-native.ps1")
    sh = _read("ops/install-native.sh")
    for text in (ps, sh):
        assert "managed override (sidecar disabled)" in text
        assert "managed override (shim-only extractor)" in text  # legacy accepted
        assert "managed override (sonnet-only)" in text     # legacy accepted
    # codex modes reach the autostart stage with the codex script, not the
    # claude one.
    assert '@("extractor-shim", "install-autostart", $shimAutostartFamily' in ps
    assert '(extractor-shim install-autostart "$shim_autostart_family"' in sh
    assert "shim_autostart_family=codex" in sh and 'elseif ($codexShimMode) { "codex" }' in ps


def test_the_shim_autostart_runs_the_stable_launcher() -> None:
    """The launcher re-executes the newest numbered runtime, so without
    --native-exe the service would record that runtime and keep running it
    after an update (or fail once it is pruned)."""
    assert '"${shim_autostart_args[@]}" --native-exe "$SHIM_PATH"' in _read("ops/install-native.sh")
    assert '$autostartArgs += @("--native-exe", $script:shimInstallPath)' in _read("ops/install-native.ps1")


def test_preflight_checks_for_no_python_tooling_on_either_platform() -> None:
    """The client is the native binary on every platform, so neither
    preflight checks for Python, venv or pipx any more (they used to, when
    the shim was a Python package); the Docker ownership check is the native
    client's ``installer preflight-check``."""
    for rel in ("ops/preflight-native.sh", "ops/preflight-native.ps1"):
        text = _read(rel)
        assert "pipx" not in text and "ensurepip" not in text, rel
        assert "installer preflight-check" in text, rel


def test_codex_installers_bootstrap_and_register_rotatable_credentials() -> None:
    for rel in ("ops/install-native.sh", "ops/install-native.ps1"):
        text = _read(rel)
        # The native client's codex-credentials step (what
        # ops/setup-codex-coordination.py --credentials did).
        assert "codex-credentials" in text, rel
        assert "setup-codex-coordination.py" not in text, rel
        assert "PSEUDOLIFE_MCP_TOKEN_FILE" in text, rel


def test_codex_installers_apply_runtime_defaults_only_after_fresh_registration() -> None:
    sh = _read("ops/install-native.sh")
    ps = _read("ops/install-native.ps1")
    for rel, text in (("ops/install-native.sh", sh), ("ops/install-native.ps1", ps)):
        # The native client's step for setup-codex-coordination.py --runtime-defaults.
        assert "codex-runtime-defaults" in text, rel
        assert "startup_timeout_sec = 240" not in text, rel
        assert "tool_timeout_sec = 180" not in text, rel
        assert "runtime defaults were not confirmed" in text, rel
    # The definition and its three fresh-registration calls: the shim
    # registration, the HTTP fallback and the explicit --transport http (#1903).
    assert sh.count("configure_codex_runtime_defaults") == 4
    assert ps.count("Set-CodexRuntimeDefaults") == 3
    assert "configure_codex_runtime_defaults" not in sh.split(
        'if existing_codex=$(codex mcp get pseudolife-memory', 1)[1].split(
            'elif [ "$TRANSPORT" = "shim" ]', 1)[0]
    assert "Set-CodexRuntimeDefaults" not in ps.split(
        '$existingCodex = codex mcp get pseudolife-memory', 1)[1].split(
            '} elseif (($Transport -eq "shim")', 1)[0]
    assert 'CODEX_RUNTIME_DEFAULTS=failed' in sh
    assert '$script:codexRuntimeDefaults = "failed"' in ps


@pytest.mark.parametrize("bash", _bash_variants() or [None], ids=lambda name: Path(name).name if name else "none")
def test_remove_legacy_for_codex_names_the_installer_not_a_python_script(tmp_path, bash):
    """#1609: the refusal names a step an installed client has."""
    if bash is None:
        pytest.skip("Bash unavailable")
    proc = subprocess.run([bash, str(ROOT / "ops/install-hook-native.sh"), "--client", "codex", "--remove-legacy"],
                          cwd=tmp_path, capture_output=True, text=True, timeout=60,
                          env={"PATH": os.environ.get("PATH", ""), "HOME": str(tmp_path)})
    assert proc.returncode == 2, proc
    assert proc.stderr == ("--remove-legacy is for Claude Code; for Codex hooks, rerun the installer with --client codex "
                           "and PSEUDOLIFE_SHIM_ENGINE=native.\n")
    assert ".py" not in proc.stderr


def test_the_plugin_readme_names_no_checkout_python_script():
    """#1609: the plugin README's Codex and update steps exist on an installed client."""
    text = _read("plugin/README.md")
    assert "setup-codex-hooks.py" not in text and "update_clients.py" not in text
    # A Docker-install rerun runs the Codex hook step non-interactively, so the
    # README names the flag that approves, not a prompt that never appears.
    flat = " ".join(text.split())
    assert "rerun the installer with `--codex-hook-trust yes`" in flat
    assert "A rerun of a Docker install does not prompt, so without that flag it approves nothing" in flat
    assert "`--client codex` replaces them, so name every client you use" in flat
    assert "approves without a prompt" not in flat
    assert "`pseudolife-mcp update --clients-only` on its" in text


INSTALLER_SHELLS = [*_bash_variants(), "powershell"]


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_completion_lists_separate_failures_in_order(tmp_path, shell):
    if shell == "powershell":
        runner = _PowerShell(tmp_path)
        path = "ops/install-native.ps1"
        setup = (
            "$clients = @('claude', 'codex', 'gemini'); $requestedClients = @('claude', 'codex')\n"
            "$hookState = @{}; $instrState = @{}\n"
            "$extractorRequested = $true; $Extractor = 'claude-only'\n"
            "$script:extractorAutostartFailure = 'Fixture extractor repair.'\n"
            "Set-ClientSetupFailure claude 'Fixture Claude repair.'\n"
            "Set-ClientSetupFailure codex 'Fixture Codex repair.'\n"
            "Set-ClientSetupFailure gemini 'Fixture Gemini repair.'\n"
            "Write-ClientHttpAuthResult claude -Existing\n"
            "Write-ClientHttpAuthResult codex -Existing\n"
        )
    else:
        runner = _Shell(shell, tmp_path)
        path = "ops/install-native.sh"
        setup = (
            "CLIENTS='claude codex gemini' REQUESTED_CLIENTS='claude codex'\n"
            "extractor_requested=1 EXTRACTOR=claude-only\n"
            "EXTRACTOR_AUTOSTART_FAILURE='Fixture extractor repair.'\n"
            "record_client_failure claude 'Fixture Claude repair.'\n"
            "record_client_failure codex 'Fixture Codex repair.'\n"
            "record_client_failure gemini 'Fixture Gemini repair.'\n"
            "check_client_http_auth claude existing\n"
            "check_client_http_auth codex existing\n"
        )
    source = _read(path)
    proc = runner.run(
        "\n".join(_marker_block(source, "client registration state")) + "\n"
        + "\n".join(_marker_block(source, "client registration helpers")) + "\n" + setup
        + "\n".join(_marker_block(source, "client setup result")) + "\n"
    )
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == [
        "Claude Code: Fixture Claude repair.",
        "Codex: Fixture Codex repair.",
        "Gemini CLI: Fixture Gemini repair.",
        "The model that reads the notes (claude-only): Fixture extractor repair.",
    ]
    assert cannot_check(proc.stdout) == [
        "The claude HTTP registration was preserved. The daemon requires a bearer token. "
        "Verify the registration's bearer credential in the client.",
        "The codex HTTP registration was preserved. The daemon requires a bearer token. "
        "Verify the registration's bearer credential in the client.",
    ]


def _finished(tmp_path, shell, bash_state, ps_state):
    """The last words of a run that reached its end in the given state."""
    if shell == "powershell":
        return _PowerShell(tmp_path).run(
            "$clients = @(); $hookState = @{}; $instrState = @{}; $Extractor = ''; $CodexHooks = 'auto'\n"
            f"$envFile = '{_q(tmp_path / 'fixture.env')}'\n"
            + "\n".join(_marker_block(_read("ops/install-native.ps1"), "client registration state")) + "\n" + ps_state + "\n"
            + "\n".join(_marker_block(_read("ops/install-native.ps1"), "client setup result")) + "\n")
    source = _read("ops/install-native.sh")
    runner = _Shell(shell, tmp_path)
    return runner.run(
        f"env_file='{runner.path(tmp_path / 'fixture.env')}'\nCLIENTS='' EXTRACTOR='' CODEX_HOOKS=auto\n"
        + bash_state + "\n" + "\n".join(_marker_block(source, "client registration state")) + "\n"
        + "\n".join(_marker_block(source, "client setup result")) + "\n", strict="set -euo pipefail")


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("mode,until", [("endpoint", "no notes are turned into facts"),
                                        ("endpoint-fallback", "the local model does its work")])
def test_a_model_that_the_daemon_cannot_reach_is_open_at_the_end(tmp_path, shell, mode, until):
    proc = _finished(tmp_path, shell, f"EXTRACTOR={mode} ENDPOINT_CONTAINER=unreachable ENDPOINT_FIX='Fixture fix.'",
                     f"$Extractor = '{mode}'; $script:endpointContainer = 'unreachable'")
    assert proc.returncode == 5, proc.stdout + proc.stderr
    [named] = needs_you(proc.stdout)
    assert named.startswith(f"The model that reads the notes ({mode}): The daemon's container cannot reach it, "
                            f"and until it can, {until}. ")
    assert named.endswith("Fixture fix." if shell != "powershell" else "the warning above says how.")


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("line,exported,given", [
    (None, "", False), ("#PSEUDOLIFE_DREAM_API_KEY=fixture-value", "", False), ("PSEUDOLIFE_DREAM_API_KEY=", "", False),
    ("PSEUDOLIFE_DREAM_API_KEY=''", "", False), ("PSEUDOLIFE_DREAM_API_KEY= # later", "", False),
    ("PSEUDOLIFE_DREAM_FALLBACK_API_KEY=fixture-value", "", False),
    ("PSEUDOLIFE_DREAM_API_KEY=fixture-value", "", True), (None, "fixture-value", True),
    # Each form that Compose reads as well.
    ("PSEUDOLIFE_DREAM_API_KEY = fixture-value", "", True), ("export PSEUDOLIFE_DREAM_API_KEY='fixture-value'", "", True),
    ('  PSEUDOLIFE_DREAM_API_KEY: "fixture-value"', "", True)])
def test_a_model_server_that_wants_a_key_is_open_until_it_has_one(tmp_path, shell, line, exported, given):
    if line is not None:
        (tmp_path / "fixture.env").write_bytes(f"OTHER=1\r\n{line}\r\n".encode())
    proc = _finished(tmp_path, shell, "EXTRACTOR=endpoint ENDPOINT_WANTS_KEY=1 ENDPOINT_CONTAINER=reachable\n"
                     f"export PSEUDOLIFE_DREAM_API_KEY='{exported}'",
                     "$Extractor = 'endpoint'; $script:endpointWantsKey = $true\n"
                     f"$env:PSEUDOLIFE_DREAM_API_KEY = '{exported}'")
    assert "fixture-value" not in proc.stdout + proc.stderr
    if given:
        assert (proc.returncode, needs_you(proc.stdout)) == (0, []), proc.stdout + proc.stderr
    else:
        [named] = needs_you(proc.stdout)
        assert proc.returncode == 5 and "PSEUDOLIFE_DREAM_API_KEY in ops/.env" in named, proc.stdout + proc.stderr


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("state,instructions,is_open", [
    ("pending", "skipped", False), ("skipped", "appended", False),
    ("unavailable", "skipped", True), ("unavailable", "appended", False)])
def test_codex_without_hooks_by_choice_still_tells_of_a_failed_setup(tmp_path, shell, state, instructions, is_open):
    proc = _finished(
        tmp_path, shell, f"CLIENTS=codex CODEX_HOOKS=skip HOOK_CODEX={state} INSTR_CODEX={instructions}",
        f"$clients = @('codex'); $CodexHooks = 'skip'; $hookState['codex'] = '{state}'\n"
        f"$instrState['codex'] = '{instructions}'; $codexSetup = @{{ recovery = 'fixture' }}")
    assert proc.returncode == (5 if is_open else 0), proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == (["Codex: Codex setup did not finish, so Codex has no written instructions either. "
                                       "Fix the problem reported above and rerun the installer."] if is_open else [])


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_an_antigravity_entry_of_the_users_own_is_named_and_not_counted(tmp_path, shell):
    note = "Custom entry preserved. Nothing to do if Antigravity reaches your bank. Fixture."
    proc = _finished(tmp_path, shell, f"CLIENTS=antigravity ANTIGRAVITY_NOTE='{note}'",
                     f"$clients = @('antigravity'); $script:antigravityNote = '{note}'")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == [] and cannot_check(proc.stdout) == [f"Google Antigravity: {note}"]
    assert "Apps set up" not in proc.stdout


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_a_step_that_was_asked_for_and_failed_is_open_at_the_end(tmp_path, shell):
    proc = _finished(tmp_path, shell, "OPTIONAL_STEPS_OPEN=$'Fixture one.\\nFixture two.\\n' CLIENT_SCHEDULE_STATE=failed",
                     "$script:optionalStepsOpen = @('Fixture one.', 'Fixture two.'); $script:clientScheduleState = 'failed'")
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == [
        "Automatic client updates were not scheduled. See the line about them above.", "Fixture one.", "Fixture two."]


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("other", [False, True], ids=["alone", "beside-an-open-point"])
def test_a_scheduler_this_computer_does_not_have_is_no_open_point(tmp_path, shell, other):
    proc = _finished(tmp_path, shell, "CLIENT_SCHEDULE_STATE=unavailable" + (" OPTIONAL_STEPS_OPEN=$'Fixture one.\\n'" if other else ""),
                     "$script:clientScheduleState = 'unavailable'" + ("; $script:optionalStepsOpen = @('Fixture one.')" if other else ""))
    assert proc.returncode == (5 if other else 0), proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == (["Fixture one."] if other else [])


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_a_printed_configuration_is_named_at_the_end(tmp_path, shell):
    """Nothing is connected until somebody pastes it."""
    proc = _finished(tmp_path, shell, "CLIENTS=generic", "$clients = @('generic')")
    assert proc.returncode == 0 and needs_you(proc.stdout) == [], proc.stdout + proc.stderr
    assert cannot_check(proc.stdout) == [
        "Any other app (generic): it reaches the memory once the configuration printed above is in its settings."]
    assert "Apps set up" not in proc.stdout


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_the_menus_word_on_antigravity_stays_in_the_menu(tmp_path, shell):
    """The closing list reads $script:antigravityNote, and PowerShell takes a
    variable of the menu with that name for the same one."""
    said = "not set up here yet: open Antigravity once first"
    [bash_line] = [line for line in _read("ops/install-native.sh").splitlines() if said in line]
    [ps_line] = [line for line in _read("ops/install-native.ps1").splitlines() if said in line]
    proc = _finished(tmp_path, shell, f"CLIENTS=claude\nantigravity_here() {{ return 1; }}\n{bash_line}",
                     "function Test-AntigravityHere { $false }\n$antigravityDir = 'missing'\n"
                     f"$clients = @('claude')\n{ps_line}")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert cannot_check(proc.stdout) == [], proc.stdout


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("home,said", [
    ("opened", "The native client stopped"), ("t3", "The native client stopped"), ("t3-unused", "Open Antigravity"),
])
def test_an_antigravity_step_without_a_report_is_a_failure(tmp_path, shell, home, said):
    """A client that stops without a word has set nothing up. T3 Code's own
    Antigravity gets as far once it has started there (#2752)."""
    if shell == "powershell":
        runner = _PowerShell(tmp_path)
        path = "ops/install-native.ps1"
        start, end = ('    if ($selectedClient -eq "antigravity") {\n', '    if ($selectedClient -eq "claude-desktop") {\n')
        setup = (
            "$clients = @('antigravity'); $requestedClients = $clients; $hookState = @{}; $instrState = @{}\n"
            f"$antigravityHome = '{_q(runner.home)}'; $antigravityDir = Join-Path $antigravityHome '.gemini/config'\n"
            "$Transport = 'shim'; $ClientOnly = $false; $clientDaemonUrl = 'http://127.0.0.1:9'\n"
            "$script:shimInstallPath = 'pseudolife-mcp'\n"
            "function Install-ShimOnce { $true }\n"
            "function Get-DesktopTokenSource { }\nfunction Get-DesktopTokensSource { }\n"
            "function Get-ClientTokenFile([string]$client) { }\n"
            "function Invoke-NativeHelper { $global:LASTEXITCODE = 137 }\n"
        )
        opening, closing = "function Install-Fixture([string]$selectedClient) {\n", "}\nInstall-Fixture antigravity\n"
    else:
        runner = _Shell(shell, tmp_path)
        path = "ops/install-native.sh"
        start, end = ('    if [ "$selected_client" = antigravity ]; then\n', '    if [ "$selected_client" = claude-desktop ]; then\n')
        setup = (
            "CLIENTS=antigravity REQUESTED_CLIENTS=antigravity TRANSPORT=shim CLIENT_ONLY=''\n"
            "CLIENT_DAEMON_URL=http://127.0.0.1:9 SHIM_OK=1 SHIM_PATH=pseudolife-mcp\n"
            "ensure_shim() { :; }\ndesktop_token_source() { :; }\ndesktop_tokens_source() { :; }\n"
            "client_token_file() { :; }\n"
            "native_helper() { [ \"$1\" != credentials ] || return 137; cat >/dev/null; return 1; }\n"
        )
        opening, closing = "for selected_client in antigravity; do\n", "done\n"
    if home == "opened":
        (runner.home / ".gemini/config").mkdir(parents=True)
    else:
        provider = runner.home / ".t3/userdata/providers/antigravity/0123/config"
        provider.mkdir(parents=True)
        if home == "t3":
            (provider / "mcp_config.json").write_text("{}", encoding="utf-8")
    source = _read(path)
    step = source[source.index(start):source.index(end)]
    proc = runner.run(
        "\n".join(_marker_block(source, "client registration state")) + "\n"
        + "\n".join(_marker_block(source, "antigravity here")) + "\n"
        + "\n".join(_marker_block(source, "client registration helpers")) + "\n" + setup + opening + step + closing
        + "\n".join(_marker_block(source, "client setup result")) + "\n"
    )
    assert proc.returncode == 5, proc.stdout + proc.stderr
    [named] = needs_you(proc.stdout)
    assert named.startswith(f"Google Antigravity: {said}")
    assert (runner.home / ".gemini/config").is_dir() == (home != "t3-unused")


def _stage(path, start, end):
    return _read(path).split(start, 1)[1].split("\n", 1)[1].split(end, 1)[0]


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_an_instruction_write_failure_is_named_at_the_end(tmp_path, shell):
    if shell == "powershell":
        runner = _PowerShell(tmp_path)
        path = "ops/install-native.ps1"
        setup = (
            "$clients = @('claude'); $requestedClients = $clients; $hookState = @{claude = 'hook'}\n"
            "$instructionChoice = 'append'\n"
        )
        continued = "Write-Output REMAINING_STEPS_FINISHED\n"
    else:
        runner = _Shell(shell, tmp_path)
        path = "ops/install-native.sh"
        setup = (
            "CLIENTS=claude REQUESTED_CLIENTS=claude HOOK_CLAUDE=hook instruction_choice=append\n"
            "CLAUDE_PLUGIN_INSTALLED=''\n"
        )
        continued = "echo REMAINING_STEPS_FINISHED\n"
    # A file in place of the parent makes the write fail even for an elevated runner.
    (runner.home / ".claude").write_text("fixture", encoding="utf-8")
    target = runner.home / ".claude" / "CLAUDE.md"
    display_path = target if shell == "powershell" else runner.path(target)
    proc = runner.run(
        setup + _stage(path, "10. standing memory instructions", "11. wire into selected MCP clients")
        .rsplit("\n#", 1)[0] + "\n" + continued
        + "\n".join(_marker_block(_read(path), "client registration state")) + "\n"
        + "\n".join(_marker_block(_read(path), "client setup result")) + "\n"
    )
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert "REMAINING_STEPS_FINISHED" in proc.stdout
    assert needs_you(proc.stdout) == [
        f"Standing instructions could not be written to {display_path}. Check permissions and rerun.",
    ]


def _extractor_failure(app, command):
    # A signed-out app is the usual cause, and only the service's own answer shows it.
    return (
        f"Shim autostart registration or start failed. If {app} is signed out, run {command} and sign in; "
        "otherwise fix the error reported above. Then rerun the installer with the same extractor mode."
    )


NAMED_EXTRACTOR_FAILURE = "The model that reads the notes (claude-only): " + _extractor_failure("Claude Code", "claude")


def _run_extractor_fixture(runner, *, mode="", answer=None, locked=False, macos=False, answers=False, signed_out=False):
    """Run choice, managed record, stubbed autostart and completion in order."""
    tmp_path = runner.tmp
    env_file = tmp_path / ".env"
    if isinstance(runner, _PowerShell):
        path = "ops/install-native.ps1"
        (tmp_path / "scheduled_task_lock.ps1").touch()
        registrar_output = 'Write-Output ("AUTOSTART " + ($args -join " "))\n'
        if locked:
            registrar_output += (
                "if ($PSNativeCommandUseErrorActionPreference) { throw 'fixture native error promotion' }\n"
                "[Console]::Error.WriteLine('Could not determine the owner of the fixture task.')\nexit 3\n"
            )
        else:
            registrar_output += "exit 19\n"
        (tmp_path / "fixture-shim.ps1").write_text(registrar_output, encoding="utf-8")
        setup = (
            f"$envFile = '{_q(env_file)}'; $EnvBegin = '{BEGIN}'; $EnvEnd = '{END}'\n"
            f"$Extractor = '{mode}'; $interactive = {'$true' if answer is not None else '$false'}\n"
            "$ClientOnly = $false; $DaemonUrl = ''; $clientList = 'generic'; $writerId = 'fixture'\n"
            "$script:BankLocation = 'local'; $CodexHooks = 'auto'; $ClaudePlugin = 'auto'\n"
            "$ClaudeLegacyHooks = 'keep'; $Transport = 'shim'\n"
            "$clients = @(); $hookState = @{}; $instrState = @{}\n"
            "$ShimPort = 0; $Model = 'haiku'\n"
            f"$PSNativeCommandUseErrorActionPreference = {'$true' if locked else '$false'}\n"
            "$script:shimInstallPath = Join-Path $PSScriptRoot 'fixture-shim.ps1'\n"
            f"function Read-Host {{ '{answer or ''}' }}\n"
            "function Assert-ExtractorArgs {}\n"
            "function Get-ExtractorEnvLines {}\n"
            "function claude { throw 'unexpected Claude invocation' }\n"
            "function codex { throw 'unexpected Codex invocation' }\n"
            "function Install-ShimOnce { return $true }\n"
            "function Get-ScheduledTask { return $null }\n"
            f"function Get-NetTCPConnection {{ {'1' if answers else '$null'} }}\n"
        )
        continued = "Write-Output REMAINING_STEPS_FINISHED\n"
    else:
        path = "ops/install-native.sh"
        launcher = runner.bin / "fixture-shim"
        registrar_output = "printf 'AUTOSTART %s\\n' \"$*\"\n"
        if locked:
            registrar_output += "echo 'Could not determine the owner of the fixture task.' >&2\nexit 3\n"
        else:
            registrar_output += "exit 19\n"
        _stub(launcher, registrar_output)
        _stub(runner.bin / "systemctl", "exit 1\n")
        system = "Darwin" if macos else "MINGW64_NT-10.0-26300" if locked else "Linux"
        setup = (
            f"uname() {{ printf '%s\\n' '{system}'; }}\n"
            # A shim whose app is signed out answers, with an error status: -f makes that a failure.
            f"curl() {{ case \" $* \" in *' -f '*) return {0 if answers and not signed_out else 22} ;; esac; return {0 if answers else 7}; }}\n"
            f"env_file='{runner.path(env_file)}' ENV_BEGIN='{BEGIN}' ENV_END='{END}'\n"
            f"EXTRACTOR='{mode}' EXTRACTOR_URL='' DAEMON_URL='' CLIENT='' EXPLICIT_ARGS=''\n"
            f"CLIENTS='' CLIENT_ONLY='' MODEL=haiku SHIM_PORT=0 SHIM_OK=1 SHIM_PATH='{runner.path(launcher)}'\n"
            "CLIENT_LIST=generic WRITER_ID=fixture BANK_LOCATION=local CODEX_HOOKS=auto CLAUDE_PLUGIN=auto\n"
            "CLAUDE_LEGACY_HOOKS=keep TRANSPORT=shim\n"
            "check_extractor_args() { :; }\n"
            "extractor_env_lines() { :; }\n"
            "ensure_shim() { :; }\n"
        )
        if answer is not None:
            setup += (
                # Answer only the extractors menu. The fixture passes its
                # script over stdin, so there is no real terminal to detect.
                "function [ { if [[ $* == '! -t 0 ]' ]]; then return 1; fi; builtin [ \"$@\"; }\n"
                f"read() {{ if [[ $* == '-r choice' ]]; then choice='{answer}'; else builtin read \"$@\"; fi; }}\n"
            )
        continued = "echo REMAINING_STEPS_FINISHED\n"
    source = _read(path)
    return runner.run(
        setup + "\n".join(_marker_block(source, "a bank on this computer") + _marker_block(source, "recorded choices")) + "\n"
        + _stage(path, "3. extractor choice", "# >>> endpoint preflight >>>")
        + "\n".join(_marker_block(source, "managed configuration")) + "\n"
        + "\n".join(_marker_block(source, "client registration state")) + "\n"
        + "\n".join(_marker_block(source, "shim autostart")) + "\n"
        + continued + "\n".join(_marker_block(source, "client setup result")) + "\n"
    )


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("choice", ["flag", "prompt", "restored", "default", "enter", "macos", "macos-runs", "macos-signed-out",
                                   "locked-flag", "locked-restored", "locked-restored-down"])
def test_extractor_autostart_failure_at_completion(tmp_path, shell, choice):
    if choice.startswith("macos") and shell == "powershell":
        pytest.skip("macOS runs the native Bash installer")
    locked = choice.startswith("locked-")
    if "restored" in choice:
        choices = {"PSEUDOLIFE_INSTALL_EXTRACTOR": "claude-only"}
        if locked:
            choices["PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED"] = "claude-only"
        (tmp_path / ".env").write_text(managed(**choices), encoding="utf-8")
    mode = "claude-only" if choice in ("flag", "macos", "macos-runs", "macos-signed-out", "locked-flag") else ""
    answer = {"prompt": "1", "enter": ""}.get(choice)
    runner = _PowerShell(tmp_path) if shell == "powershell" else _Shell(shell, tmp_path)
    proc = _run_extractor_fixture(runner, mode=mode, answer=answer, locked=locked, macos=choice.startswith("macos"),
                                  answers=choice in ("macos-runs", "macos-signed-out", "locked-restored"),
                                  signed_out=choice == "macos-signed-out")
    output = proc.stdout + proc.stderr
    assert "REMAINING_STEPS_FINISHED" in proc.stdout
    assert proc.returncode == (0 if choice in ("default", "enter", "locked-restored", "macos-runs") else 5), output
    assert ("AUTOSTART extractor-shim install-autostart claude" in proc.stdout) == (
        choice in ("flag", "prompt", "restored") or locked
    )
    if choice in ("flag", "prompt", "restored"):
        assert needs_you(proc.stdout) == [NAMED_EXTRACTOR_FAILURE]
    elif choice in ("locked-flag", "locked-restored-down"):
        assert proc.stderr.splitlines() == ["Could not determine the owner of the fixture task."]
        assert needs_you(proc.stdout) == [
            "The model that reads the notes (claude-only): An existing Windows scheduled task was left unchanged "
            "because it was registered from an elevated shell, belongs to another account, or its run-as account could "
            "not be verified. Ask the task owner or a Windows administrator to remove it before rerunning the installer "
            "with the same extractor mode.",
        ]
    elif choice == "locked-restored":
        assert proc.stderr.splitlines() == ["Could not determine the owner of the fixture task."]
        assert needs_you(proc.stdout) == []
    elif choice == "macos-runs":
        [note] = cannot_check(proc.stdout)
        assert note.startswith("The extractor shim runs now. After a restart of this computer: ")
        assert needs_you(proc.stdout) == []
    elif choice == "macos-signed-out":
        assert cannot_check(proc.stdout) == [] and needs_you(proc.stdout) == [
            "The model that reads the notes (claude-only): its shim runs, but says that it cannot work yet, usually "
            "because its app is signed out. The reason: curl http://127.0.0.1:8082/health"]
    elif choice == "macos":
        lead = "WARNING: Native shim autostart is unavailable on macOS. Start the shim by hand with "
        tail = ", or rerun the installer with --extractor sidecar."
        [line] = proc.stderr.splitlines()
        assert needs_you(proc.stdout) == [line.removeprefix("WARNING: ")]
        assert line.startswith(lead) and line.endswith(tail)
        assert shlex.split(line[len(lead):-len(tail)]) == [
            runner.path(runner.bin / "fixture-shim"), "extractor-shim", "claude", "--repo", runner.path(ROOT),
            "--port", "8082", "--model", "haiku",
        ]
    else:
        assert needs_you(proc.stdout) == []
        assert "Extractor mode: sidecar" in proc.stdout
        assert proc.stderr == ""


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("selection", ["flag", "prompt"])
def test_explicit_extractor_failure_survives_a_plain_rerun(tmp_path, shell, selection):
    runner = _PowerShell(tmp_path) if shell == "powershell" else _Shell(shell, tmp_path)
    first = _run_extractor_fixture(
        runner, mode="claude-only" if selection == "flag" else "",
        answer="1" if selection == "prompt" else None,
    )
    record = (tmp_path / ".env").read_text(encoding="utf-8")
    second = _run_extractor_fixture(runner)
    for proc in (first, second):
        assert proc.returncode == 5, proc.stdout + proc.stderr
        assert needs_you(proc.stdout) == [NAMED_EXTRACTOR_FAILURE]
    assert "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=claude-only\n" in record
    assert "Managed configuration unchanged" in second.stdout


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("marker", [None, "openai-only", "decoy"], ids=["old", "mismatch", "client-value"])
def test_only_matching_managed_provenance_restores_an_explicit_extractor(tmp_path, shell, marker):
    choices = {"PSEUDOLIFE_INSTALL_EXTRACTOR": "claude-only"}
    if marker == "decoy":
        choices["PSEUDOLIFE_INSTALL_CLIENT_REQUESTED"] = "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=claude-only"
    elif marker:
        choices["PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED"] = marker
    # A marker outside the managed block cannot promote a restored choice.
    (tmp_path / ".env").write_text(
        "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=claude-only\n" + managed(**choices), encoding="utf-8")
    runner = _PowerShell(tmp_path) if shell == "powershell" else _Shell(shell, tmp_path)
    proc = _run_extractor_fixture(runner)
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == [NAMED_EXTRACTOR_FAILURE]


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_default_clears_an_explicit_extractor_marker(tmp_path, shell):
    runner = _PowerShell(tmp_path) if shell == "powershell" else _Shell(shell, tmp_path)
    env_file = tmp_path / ".env"
    first = _run_extractor_fixture(runner, mode="claude-only")
    assert first.returncode == 5, first.stdout + first.stderr
    marker = "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=claude-only\n"
    assert marker in env_file.read_text(encoding="utf-8")
    # With the saved mode missing, the managed configuration falls back to sidecar.
    env_file.write_text(managed(PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED="claude-only"), encoding="utf-8")
    default = _run_extractor_fixture(runner, answer="")
    assert default.returncode == 0, default.stdout + default.stderr
    assert "Extractor mode: sidecar" in default.stdout
    assert "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=" not in env_file.read_text(encoding="utf-8")


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_new_explicit_extractor_replaces_the_saved_marker(tmp_path, shell):
    env_file = tmp_path / ".env"
    env_file.write_text(
        managed(PSEUDOLIFE_INSTALL_EXTRACTOR="claude-only",
                PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED="claude-only"),
        encoding="utf-8",
    )
    runner = _PowerShell(tmp_path) if shell == "powershell" else _Shell(shell, tmp_path)
    proc = _run_extractor_fixture(runner, mode="openai-only")
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == ["The model that reads the notes (openai-only): " + _extractor_failure("Codex", "codex login")]
    record = env_file.read_text(encoding="utf-8")
    assert "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=openai-only\n" in record
    assert "PSEUDOLIFE_INSTALL_EXTRACTOR_REQUESTED=claude-only\n" not in record


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
@pytest.mark.parametrize("requested", [True, False], ids=["requested", "detected"])
def test_claude_hook_credentials_failure_at_completion(tmp_path, shell, requested):
    config = tmp_path / "active profile"
    settings = config / "settings.json"
    if shell == "powershell":
        runner = _PowerShell(tmp_path)
        path = "ops/install-native.ps1"
        setup = (
            f"$clients = @('claude'); $requestedClients = {'$clients' if requested else '@()'}\n"
            "$hookState = @{claude = 'hook'}; $instrState = @{}\n"
            "$DaemonUrl = 'http://127.0.0.1:9'; $ClientOnly = $true; $TokenFile = 'fixture.token'\n"
            f"$env:CLAUDE_CONFIG_DIR = '{_q(config)}'\n"
            "$PSNativeCommandUseErrorActionPreference = $true\n"
            "function Invoke-NativeHelper {\n"
            "    if ($args[0] -ne 'credentials' -or $args[1] -ne 'claude-settings-env') { throw 'Unexpected helper' }\n"
            "    if ($PSNativeCommandUseErrorActionPreference) { throw 'fixture native error promotion' }\n"
            "    $global:LASTEXITCODE = 19\n"
            "    '{\"status\":\"failed\",\"error\":\"fixture settings write failed\"}'\n"
            "}\n"
        )
        settings_display = str(settings)
        continued = "Write-Output REMAINING_STEPS_FINISHED\n"
    else:
        runner = _Shell(shell, tmp_path)
        path = "ops/install-native.sh"
        setup = (
            f"CLIENTS=claude REQUESTED_CLIENTS='{'claude' if requested else ''}' HOOK_CLAUDE=hook\n"
            "DAEMON_URL=http://127.0.0.1:9 CLIENT_ONLY=1 TOKEN_FILE=fixture.token\n"
            f"CLAUDE_CONFIG_DIR='{runner.path(config)}'\n"
            "native_helper() {\n"
            "    [ \"$1 $2\" = 'credentials claude-settings-env' ] || return 2\n"
            "    echo '{\"status\":\"failed\",\"error\":\"fixture settings write failed\"}'\n"
            "    return 19\n"
            "}\n"
        )
        settings_display = runner.path(settings)
        continued = "echo REMAINING_STEPS_FINISHED\n"
    source = _read(path)
    proc = runner.run(
        setup + "\n".join(_marker_block(source, "client registration state")) + "\n"
        + "\n".join(_marker_block(source, "client token files")) + "\n"
        + continued + "\n".join(_marker_block(source, "client setup result")) + "\n"
    )
    assert proc.returncode == 5, proc.stdout + proc.stderr
    assert "REMAINING_STEPS_FINISHED" in proc.stdout
    assert "fixture settings write failed" in proc.stdout + proc.stderr
    assert needs_you(proc.stdout) == [
        "Claude Code: Hook credentials were not written. "
        f"Set the daemon URL and token file in the env block of {settings_display} as shown above."
    ]


@pytest.mark.parametrize("shell", INSTALLER_SHELLS, ids=lambda name: Path(name).name)
def test_settings_that_another_server_works_with_stay_and_one_line_says_why(tmp_path, shell):
    """The client left Claude Code's settings alone: its reason is printed,
    and the install goes on and counts as complete."""
    why = "Claude Code's hooks did not get their login, because fixture reason"
    if shell == "powershell":
        runner = _PowerShell(tmp_path)
        path = "ops/install-native.ps1"
        setup = (
            "$clients = @('claude'); $requestedClients = $clients\n"
            "$hookState = @{claude = 'hook'}; $instrState = @{}\n"
            "$DaemonUrl = 'http://127.0.0.1:9'; $ClientOnly = $true; $TokenFile = 'fixture.token'\n"
            f"$env:CLAUDE_CONFIG_DIR = '{_q(tmp_path / 'profile')}'\n"
            "function Invoke-NativeHelper {\n"
            "    if ($args[1] -ne 'claude-settings-env') { throw 'Unexpected helper' }\n"
            "    $global:LASTEXITCODE = 0\n"
            f"    '{_q(json.dumps({'status': 'held', 'backup': None, 'recovery': why}))}'\n"
            "}\n"
        )
    else:
        runner = _Shell(shell, tmp_path)
        path = "ops/install-native.sh"
        setup = (
            "CLIENTS=claude REQUESTED_CLIENTS=claude HOOK_CLAUDE=hook\n"
            "DAEMON_URL=http://127.0.0.1:9 CLIENT_ONLY=1 TOKEN_FILE=fixture.token\n"
            f"CLAUDE_CONFIG_DIR='{runner.path(tmp_path / 'profile')}'\n"
            "native_helper() {\n"
            '    case "$1 $2" in\n'
            """    'credentials claude-settings-env') echo '{"status": "held", "backup": null}' ;;\n"""
            f"""    'json-field recovery') cat >/dev/null; printf '%s' "{why}" ;;\n"""
            "    *) return 2 ;;\n"
            "    esac\n"
            "}\n"
        )
    source = _read(path)
    proc = runner.run(
        setup + "\n".join(_marker_block(source, "client registration state")) + "\n"
        + "\n".join(_marker_block(source, "client token files")) + "\n"
        + "\n".join(_marker_block(source, "client setup result")) + "\n"
    )
    said = " ".join((proc.stdout + proc.stderr).split())
    assert proc.returncode == 0, said
    assert said.count(f"{why}.") == 1, said
    assert "incomplete" not in said and "Hook credentials were not written" not in said


def test_install_sh_shim_failure_falls_back_instead_of_aborting() -> None:
    """A failed shim install must leave SHIM_OK unset so the HTTP fallback
    fires, not kill the run via errexit (issue #176). The native client
    install is the condition of an `if`, so errexit is suspended around it,
    and its own failure paths return a status instead of exiting."""
    sh = _read("ops/install-native.sh")
    ensure = sh[sh.index("ensure_shim() {"):]
    ensure = ensure[:ensure.index("\n}\n")]
    assert "    if native_install; then" in ensure
    install = sh[sh.index("native_install() {"):]
    install = install[:install.index("\n}\n")]
    # The install's status is captured rather than piped, so exit 3 (a
    # refused move, issue #1632) can be told apart; any other failure still
    # returns 1 instead of exiting.
    assert '--version "$NATIVE_VERSION")" || native_install_status=$?' in install
    assert '[ "$native_install_status" = 0 ] || return 1' in install
    assert "|| return 1" in install.split("SHIM_PATH=", 1)[0]


def test_installers_register_the_shim_autostart_after_installing_the_shim() -> None:
    """The MCP shim install (pipx, or pip --user) is what puts the package
    where an interpreter imports it on a host without a checkout venv, so the
    autostart registration must run after it, or the picker builds a venv of
    its own that the installer then duplicates a few steps later."""
    sh = _read("ops/install-native.sh")
    ps = _read("ops/install-native.ps1")
    assert sh.index("ensure_shim() {") < sh.index("CLI shim autostart (Claude / Codex modes)")
    assert ps.index("function Install-ShimOnce") < ps.index("CLI shim autostart (Claude / Codex modes)")
    # And it sits OUTSIDE every stage range the installer tests execute
    # (stages 9 through the '12. health' header, and stage 11's loop up to
    # that header): a test that reached it would call the real systemctl
    # or Task Scheduler and could disable a live shim on the machine running
    # the suite. Before the health wait, so an unhealthy daemon still leaves
    # the autostart registered.
    for text, health, wait in (
            (sh, "\n# ── 12. health", 'step "Waiting for the daemon to report healthy..."'),
            (ps, "\n# -- 12. health", 'Step "Waiting for the daemon to report healthy..."')):
        start = text.index("# >>> shim autostart >>>")
        assert text.count("# >>> shim autostart >>>") == 1
        assert text.index(health) < start < text.index("# <<< shim autostart <<<") < text.index(wait)
    # The failure hint names the interpreter refusal beside the systemd one.
    assert "extractor-shim install-autostart" in sh.split("CLI shim autostart (Claude / Codex modes)", 1)[1]


def test_installers_wire_claude_desktop_through_the_shared_register_script() -> None:
    """Claude Desktop has no `mcp add` CLI and launches MCP servers with a
    sanitized environment (no PATH extras, no user env vars), so its entry
    is merged into claude_desktop_config.json by the native client's
    claude-desktop step (ops/register_claude_desktop.py's logic) — one
    implementation both installers call — with the shim's ABSOLUTE
    path and, for a token-gated daemon, a token FILE path: never a token
    value, never a reliance on the OS environment (2026-09-19 incident:
    four days of 401s behind "unhandled errors in a TaskGroup")."""
    sh = _read("ops/install-native.sh")
    ps = _read("ops/install-native.ps1")
    for text, rel, call in ((sh, "install-native.sh", "native_helper claude-desktop"),
                            (ps, "install-native.ps1", "Invoke-NativeHelper claude-desktop")):
        assert call in text, rel
        assert "--writer-id" in text and "--token-file" in text, rel
        assert "Claude Desktop" in text, rel          # menu + ladder
        assert "fully quit" in text, rel              # the relaunch step
        assert "sanitized environment" in text, rel   # the why, in the script
        # The token VALUE reaches the registrar only by env-var NAME, so it
        # never appears on a command line or in the config file.
        assert "--token-from-env PSEUDOLIFE_INSTALLER_TOKEN" in text.replace(
            '", "', " ").replace('"', ""), rel
        assert "--token " not in text and '"--token"' not in text, rel
        assert "PSEUDOLIFE_MCP_TOKEN=" not in text.split("claude-desktop", 1)[1].split(
            "generic", 1)[0].replace("PSEUDOLIFE_MCP_TOKEN=<token>", ""), rel
    # Provider validation admits it, in both spellings of the list.
    assert 'claude|claude-desktop|codex|gemini|antigravity|generic) expanded="$expanded $tok"' in sh
    assert '{ $_ -in "claude", "claude-desktop", "codex", "gemini", "antigravity", "generic" }' in ps
    # Preflight accepts it (install.* passes the list straight through).
    for rel in ("ops/preflight-native.sh", "ops/preflight-native.ps1"):
        assert "claude-desktop" in _read(rel), rel
    # The synced capability matrix names it.
    matrix = "\n".join(_heredoc_payload(_marker_block(sh, "capability-matrix")))
    assert "Claude Desktop" in matrix
    # A single-client Desktop install gets its own daemon-side writer id.
    assert "claude-desktop) WRITER_ID=claude-desktop" in sh
    assert '"claude-desktop" { "claude-desktop" }' in ps


def test_install_ps1_puts_the_launcher_on_the_user_path_and_says_so_in_the_summary() -> None:
    """Once the native client installs, the launcher directory goes first on
    the user PATH (HKCU only), so `pseudolife-mcp` in a new terminal is the
    launcher rather than an older pipx copy (2026-09-29); the outcome is
    repeated in the summary, before the board line, marked [!] when the step
    failed."""
    ps = _read("ops/install-native.ps1")
    native = ps[ps.index("function Install-NativeClient"):]
    native = native[:native.index("\n}\n")]
    assert "Add-NativeLauncherToUserPath $launcher" in native
    assert native.index("Add-NativeLauncherToUserPath") < native.index("return $launcher")
    add_path = ps[ps.index("function Add-NativeLauncherToUserPath"):]
    add_path = add_path[:add_path.index("\n}\n")]
    assert '& (Join-Path $repo "ops/add-user-path.ps1") -Dir $dir' in add_path
    # a test or custom layout (PSEUDOLIFE_SHIM_LAUNCHER) never touches PATH
    assert "if ($env:PSEUDOLIFE_SHIM_LAUNCHER) { return $null }" in add_path
    helper = _read("ops/add-user-path.ps1")
    # %VAR% entries stay as written: the raw value, written back with its kind
    assert "DoNotExpandEnvironmentNames" in helper
    assert '$key.SetValue("Path", ((@($dir) + $rest) -join ";"), $kind)' in helper
    assert "Registry]::CurrentUser" in helper and "LocalMachine" not in helper
    assert "add-user-path.ps1" in _read("ops/install-native.sh")
    once = ps[ps.index("function Install-ShimOnce"):]
    once = once[:once.index("\n}\n")]
    assert once.index("Install-NativeClient") < once.index("$script:shimInstallResult = $true")
    summary = ps[ps.index('if ($script:shimPathNotes.Count -gt 0) {'):]
    assert summary.index("Launcher on PATH") < summary.index("# >>> board line >>>")
    assert '$pathMarker = if ($script:shimPathState -eq "failed") { "[!]" } else { "[x]" }' in summary
    # the machine's variables are never written (the login check reads them)
    assert not re.search(r"SetEnvironmentVariable\(.*Machine", ps) and "LocalMachine" not in ps
