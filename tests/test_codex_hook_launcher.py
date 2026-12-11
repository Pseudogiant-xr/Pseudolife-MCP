"""Manual Codex hook copies behind one stable launcher, and the plugin's
Codex-approved hook definitions.

Codex approves a hook by its definition (the command, timeout, async and
statusMessage), not by the script the command runs: measured on Codex
0.158.0 on 2026-09-30, editing a script left ``currentHash`` unchanged and
editing the command changed it. That still holds for manual copies; from
Codex 0.164.0 a plugin hook's approval also covers a hash of the whole
plugin copy (``rust/shim/src/setup/codex_hook_trust.rs``), which these pins
do not model. The manual commands name a launcher
(``run.sh`` / ``run.ps1``) beside content-addressed bundles, which runs the
bundle ``current`` names. The native installer writes and refreshes them
(``rust/shim/src/cli/installer/codex_hooks``; its Rust tests cover install,
refresh and the earlier releases' launchers, and
``rust/shim/src/setup/codex_launchers.rs`` pins the launchers' sha256). This
file runs the launcher bytes the native client ships, read from that Rust
source, and pins the plugin's hook definitions Codex approves.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.rust_consts import _unescape

ROOT = Path(__file__).resolve().parents[1]
LAUNCHERS_RS = ROOT / "rust" / "shim" / "src" / "setup" / "codex_launchers.rs"


def _byte_const(name: str) -> bytes:
    """``pub const NAME: &[u8] = b"...";`` from the native launcher source."""
    text = LAUNCHERS_RS.read_text(encoding="utf-8")
    match = re.search(rf'^pub const {name}: &\[u8\] = b"((?:[^"\\]|\\.)*)";$', text, re.M | re.S)
    if not match:
        raise AssertionError(f"{LAUNCHERS_RS} has no byte-string const {name}")
    return _unescape(match[1]).encode("utf-8")


LAUNCHERS = {"run.sh": _byte_const("RUN_SH"), "run.ps1": _byte_const("RUN_PS1")}


def test_the_launchers_read_from_the_native_source_are_the_pinned_ones():
    """The bytes these tests run are the ones the Rust test pins."""
    assert {name: hashlib.sha256(data).hexdigest() for name, data in LAUNCHERS.items()} == {
        "run.sh": "24443d25914314c21b81081fa7adbcd0e577860e6a7adb69c9326835998f239b",
        "run.ps1": "2c436e82c4a934bace34d37d73dd0ec9ea398078affaf2151c46b3ac403a0ddb",
    }


def _hooks_root(home: Path) -> Path:
    return home / "pseudolife" / "hooks"


# ── the launchers themselves ───────────────────────────────────────────────

def _bash() -> str | None:
    if os.name != "nt":
        return shutil.which("bash")
    git = shutil.which("git")
    for candidate in ([Path(git).parents[1] / "bin/bash.exe", Path(git).parents[2] / "bin/bash.exe"] if git else []):
        if candidate.is_file():
            return str(candidate)
    return None


def _fake_bundle(home: Path, name: str = "b" * 20) -> Path:
    root = _hooks_root(home)
    bundle = root / name
    bundle.mkdir(parents=True)
    (bundle / "session-start.sh").write_bytes(
        b'printf "args=%s stdin=%s codex=%s dir=%s" "$*" "$(cat)" "$PSEUDOLIFE_CODEX_HOOK" '
        b'"$(basename "$(dirname "$0")")"\n')
    (bundle / "lifecycle.ps1").write_text(
        "param([string]$Event)\n$in = [Console]::In.ReadToEnd()\n"
        "Write-Output \"event=$Event stdin=$in dir=$(Split-Path -Leaf $PSScriptRoot)\"\nexit 3\n",
        encoding="utf-8")
    for launcher, data in LAUNCHERS.items():
        (root / launcher).write_bytes(data)
    (root / "current").write_text(name + "\n", encoding="utf-8")
    return root


def test_the_bash_launcher_runs_the_current_bundle_with_its_arguments_and_input(tmp_path):
    bash = _bash()
    if not bash:
        pytest.skip("Bash is not installed")
    root = _fake_bundle(tmp_path)
    run = subprocess.run([bash, (root / "run.sh").as_posix(), "session-start.sh", "memory-policy"],
                         input=b'{"session_id":"s"}', capture_output=True, timeout=60,
                         env=dict(os.environ, PSEUDOLIFE_CODEX_HOOK="1"))
    assert run.returncode == 0, run.stderr
    assert run.stdout.decode() == 'args=memory-policy stdin={"session_id":"s"} codex=1 dir=' + "b" * 20
    # a pointer that is not a bundle name, or a script that is not a hook,
    # runs nothing and says so: a silent exit would drop the briefing unseen
    for pointer, script in (("../x", "session-start.sh"), ("b" * 20, "../../evil.sh")):
        (root / "current").write_text(pointer, encoding="utf-8")
        run = subprocess.run([bash, (root / "run.sh").as_posix(), script], input=b"",
                             capture_output=True, timeout=60)
        assert run.returncode == 1 and run.stdout == b"" and b"PseudoLife" in run.stderr


def test_the_powershell_launcher_runs_the_current_bundle_with_its_event_input_and_exit_code(tmp_path):
    pwsh = shutil.which("pwsh")
    if not pwsh:
        pytest.skip("pwsh is not installed")
    root = _fake_bundle(tmp_path)
    run = subprocess.run([pwsh, "-NoProfile", "-File", str(root / "run.ps1"), "-Event", "SessionStart"],
                         input=b'{"session_id":"s"}', capture_output=True, timeout=60)
    assert run.returncode == 3, run.stderr
    assert run.stdout.decode().strip() == 'event=SessionStart stdin={"session_id":"s"} dir=' + "b" * 20
    (root / "current").write_text("..\\x", encoding="utf-8")
    run = subprocess.run([pwsh, "-NoProfile", "-File", str(root / "run.ps1"), "-Event", "SessionStart"],
                         input=b"", capture_output=True, timeout=60)
    assert run.returncode == 1 and run.stdout.strip() == b"" and b"PseudoLife" in run.stderr


# ── the plugin's hooks.json: raw definition review guard ────────────────────

# sha256 over raw plugin handler fields, in order. Codex hashes normalized
# definitions: SessionEnd/Interrupt timeouts normalize before hashing, so a
# clamp-only 10 -> 3 change leaves trust unchanged (openai/codex b741e480,
# discovery.rs, confirmed 2026-10-03). Scripts are not hashed. When a raw
# definition changes, update this review pin, check Codex's normalized trust
# behavior and describe it in the CHANGELOG; approve only if Codex asks.
# 2026-10-05: Stop timeout 3600 -> 1209600 (the Claude Code watcher lasts while
# the session is open). Stop is not clamped, so Codex asks for approval once.
# 2026-11-07: a StopFailure handler added (Claude Code's re-arm after a failed
# turn). Codex 0.167.0 skips the unknown event: hooks/list shows no error and
# no StopFailure handler, and the existing handlers keep their trusted
# currentHash, so Codex asks for nothing.
CODEX_APPROVED_HOOKS = "2e43e3306caeee0bba732645d1781ec530f812a2b40f7d331f19c5017a162917"


@pytest.mark.parametrize("event, cap", [
    ("UserPromptSubmit", None), ("SessionStart", None), ("SessionEnd", 3),
    ("Stop", None), ("StopFailure", None), ("SubagentStart", None), ("SubagentStop", None),
    ("PreToolUse", None),
])
def test_plugin_handlers_fit_codex_event_timeout_caps(event, cap):
    """Codex clamps only SessionEnd/Interrupt, not the other events.

    Confirmed 2026-10-03 in openai/codex b741e480, hooks/src/engine/
    discovery.rs normalize_command_hook: other events use the configured
    value (600 seconds by default), with no upper cap.
    """
    manifest = json.loads((ROOT / "plugin/hooks/hooks.json").read_text(encoding="utf-8"))["hooks"]
    for group in manifest[event]:
        for handler in group["hooks"]:
            assert handler["timeout"] >= 1
            if cap is not None:
                assert handler["timeout"] <= cap


def _codex_approved_fields() -> list:
    manifest = json.loads((ROOT / "plugin" / "hooks" / "hooks.json").read_text(encoding="utf-8"))["hooks"]
    return [[event, g, h, group.get("matcher"),
             handler.get("command"), handler.get("commandWindows"), handler.get("timeout"),
             handler.get("async"), handler.get("statusMessage")]
            for event, groups in manifest.items()
            for g, group in enumerate(groups)
            for h, handler in enumerate(group["hooks"])]


def test_the_plugins_codex_approved_hook_definitions_are_pinned():
    digest = hashlib.sha256(json.dumps(_codex_approved_fields(), sort_keys=True).encode()).hexdigest()
    assert digest == CODEX_APPROVED_HOOKS, (
        "plugin/hooks/hooks.json changed raw handler fields (command, commandWindows, timeout, async, "
        "statusMessage, matcher) or added a handler. Codex hashes normalized definitions, so a raw change "
        "may preserve trust. Prefer putting behavior in a script, which Codex does not hash. If needed, "
        f"set CODEX_APPROVED_HOOKS = {digest!r}, check Codex's normalized trust behavior and describe it "
        "in the CHANGELOG; approve only if Codex asks.")
