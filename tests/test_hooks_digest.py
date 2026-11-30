"""Same version, different hooks: the plugin's hooks digest travels with its
version so the briefing can say when a cached plugin is behind master.

2026-09-21: master changed the plugin's hooks without a version bump (the
plugin version is pinned to the package version), so `/plugin update`
answered "already at the latest version" and the version handshake from
#326 saw two equal strings. The daemon now publishes a digest of the hook
scripts it was built with; the SessionStart hooks send a digest of the
scripts beside them; equal versions with different digests open the
briefing with one line naming the update command. The digest is the same
function on every side — these tests pin that the bash hook, the
PowerShell hook and the daemon agree byte for byte, CRLF or LF.

The daemon's side (``hooks_digest`` in rust/daemon/src/health.rs) and its
notice are tested there; these tests pin the hooks' side to the same
definition and the same script list.
"""
from __future__ import annotations

import re
import shutil
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest

from rust.cli_harness._plugin_hooks import HOOK_SCRIPTS, hooks_digest as _hooks_digest
from tests.hook_helpers import (
    ROOT, bash_run, hook_env as _hook_env, pwsh_run, recording_daemon as _recording_daemon,
)

# The digest the daemon reports, in Python (rust/cli_harness/_plugin_hooks.py;
# rust/daemon/src/health.rs keeps the same list and rule).
SCRIPTS = HOOK_SCRIPTS


REPO_DIGEST = _hooks_digest(ROOT / "plugin/hooks")


# ── the script list ─────────────────────────────────────────────────────────

def test_the_digest_covers_every_hook_script_the_plugin_ships():
    """A script left out of the digest can go stale in a cached plugin with
    no notice: the 2026-09-21 failure, one script at a time."""
    shipped = {p.name for p in (ROOT / "plugin/hooks").iterdir() if p.suffix in (".sh", ".ps1")}
    health = (ROOT / "rust" / "daemon" / "src" / "health.rs").read_text(encoding="utf-8")
    daemon = re.search(r"const HOOK_SCRIPTS: \[&str; \d+\] = \[(.*?)\];", health, re.S)
    assert daemon, "HOOK_SCRIPTS moved out of rust/daemon/src/health.rs"
    assert tuple(re.findall(r'"([^"]+)"', daemon.group(1))) == SCRIPTS
    assert set(SCRIPTS) == shipped


def test_daemon_image_ships_the_hook_scripts_and_points_at_them():
    dockerfile = (ROOT / "ops/Dockerfile.daemon-rust").read_text(encoding="utf-8")
    assert "COPY plugin/hooks /app/plugin/hooks" in dockerfile
    assert "PSEUDOLIFE_PLUGIN_DIR=/app/plugin" in dockerfile


# ── the hooks send the same digest the daemon computes ──────────────────────

def _sent(paths):
    assert len(paths) == 1
    return parse_qs(urlsplit(paths[0]).query)


def test_bash_hook_sends_the_checkout_digest(tmp_path):
    server, worker, paths = _recording_daemon()
    try:
        bash_run(ROOT / "plugin/hooks/session-start.sh", input="{}",
                 env=_hook_env(tmp_path, server.server_port))
    finally:
        server.shutdown(); server.server_close(); worker.join(timeout=2)
    assert _sent(paths)["plugin_hooks_digest"] == [REPO_DIGEST]


def test_native_hook_sends_the_checkout_digest(tmp_path):
    server, worker, paths = _recording_daemon()
    try:
        pwsh_run("-Command", f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart",
                 input="{}", env=_hook_env(tmp_path, server.server_port))
    finally:
        server.shutdown(); server.server_close(); worker.join(timeout=2)
    assert _sent(paths)["plugin_hooks_digest"] == [REPO_DIGEST]


@pytest.mark.parametrize("newline", ["\n", "\r\n"], ids=["lf", "crlf"])
@pytest.mark.parametrize("hook", ["bash", "native"])
def test_a_copy_of_the_scripts_sends_the_same_digest_in_either_line_ending(tmp_path, hook, newline):
    """A copy of the plugin's hook scripts may arrive without a manifest,
    and a Windows marketplace clone may be checked out CRLF. Neither may
    read as a different plugin."""
    copy = tmp_path / "hooks-copy"
    copy.mkdir()
    for name in SCRIPTS:
        text = (ROOT / "plugin/hooks" / name).read_bytes().replace(b"\r\n", b"\n")
        # POSIX bash will not run a CRLF script at all (exit 2 on Linux CI),
        # which is bash's concern, not the digest's: the script that runs
        # stays LF in the bash variant; the others carry the CRLF case.
        keep_lf = hook == "bash" and name == "session-start.sh"
        (copy / name).write_bytes(text if keep_lf else text.replace(b"\n", newline.encode()))
    server, worker, paths = _recording_daemon()
    try:
        env = _hook_env(tmp_path, server.server_port)
        if hook == "bash":
            bash_run(copy / "session-start.sh", input="{}", env=env)
        else:
            pwsh_run("-Command", f"& '{copy.as_posix()}/lifecycle.ps1' -Event SessionStart",
                     input="{}", env=env)
    finally:
        server.shutdown(); server.server_close(); worker.join(timeout=2)
    sent = _sent(paths)
    assert sent["plugin_hooks_digest"] == [REPO_DIGEST]
    assert "plugin_version" not in sent  # no manifest beside a bare copy


@pytest.mark.parametrize("hook", ["bash", "native"])
def test_a_copy_missing_a_hook_script_sends_no_digest(tmp_path, hook):
    """A copy without every script (a manual Codex bundle has six: no
    stop-wake.sh, subagent-board-guard.sh or subagent-board.sh) has no digest
    to send, and no plugin manifest, so it sends no plugin version either."""
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    for name in SCRIPTS:
        if name not in ("stop-wake.sh", "subagent-board-guard.sh", "subagent-board.sh"):
            shutil.copyfile(ROOT / "plugin/hooks" / name, bundle / name)
    server, worker, paths = _recording_daemon()
    try:
        env = _hook_env(tmp_path, server.server_port)
        if hook == "bash":
            bash_run(bundle / "session-start.sh", input="{}", env=env)
        else:
            pwsh_run("-Command", f"& '{bundle.as_posix()}/lifecycle.ps1' -Event SessionStart",
                     input="{}", env=env)
    finally:
        server.shutdown(); server.server_close(); worker.join(timeout=2)
    sent = _sent(paths)
    assert "plugin_hooks_digest" not in sent and "plugin_version" not in sent


# ── the hooks report the launcher when PATH does not find it ───────────────

def _fake_launcher(tmp_path: Path, windows: bool) -> Path:
    launcher = tmp_path / "launcher bin" / ("pseudolife-mcp.exe" if windows else "pseudolife-mcp")
    launcher.parent.mkdir(parents=True)
    launcher.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    launcher.chmod(0o755)
    return launcher


@pytest.mark.parametrize("hook", ["bash", "native"])
def test_the_hooks_report_a_launcher_path_does_not_find(tmp_path, hook):
    import os
    launcher = _fake_launcher(tmp_path, windows=(hook == "native" and os.name == "nt"))
    server, worker, paths = _recording_daemon()
    try:
        env = _hook_env(tmp_path, server.server_port)
        env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(launcher)
        if hook == "bash":
            bash_run(ROOT / "plugin/hooks/session-start.sh", input="{}", env=env)
        else:
            pwsh_run("-Command", f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart",
                     input="{}", env=env)
    finally:
        server.shutdown(); server.server_close(); worker.join(timeout=2)
    sent = _sent(paths)
    reported = sent["launcher"][0]
    assert "launcher bin" in reported and reported.endswith(launcher.name)


@pytest.mark.parametrize("hook", ["bash", "native"])
def test_the_hooks_send_no_launcher_when_path_finds_it(tmp_path, hook):
    import os
    launcher = _fake_launcher(tmp_path, windows=(hook == "native" and os.name == "nt"))
    server, worker, paths = _recording_daemon()
    try:
        env = _hook_env(tmp_path, server.server_port)
        env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(launcher)
        env["PATH"] = str(launcher.parent) + os.pathsep + env["PATH"]
        if hook == "bash":
            bash_run(ROOT / "plugin/hooks/session-start.sh", input="{}", env=env)
        else:
            pwsh_run("-Command", f"& '{ROOT.as_posix()}/plugin/hooks/lifecycle.ps1' -Event SessionStart",
                     input="{}", env=env)
    finally:
        server.shutdown(); server.server_close(); worker.join(timeout=2)
    assert "launcher" not in _sent(paths)
