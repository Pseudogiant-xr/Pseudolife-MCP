"""How the installers wire Claude Desktop: the entry name and token sources
they hand the native client's ``installer claude-desktop`` step.

The step itself (the JSON merge, the legacy-name move, the token file and
the client probe) is tested in Rust, in
rust/shim/src/cli/installer/claude_desktop_tests.rs and
rust/shim/tests/cli_installer_desktop_contract.rs.
"""
from __future__ import annotations

import re
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
INSTALLERS = ("ops/install-native.sh", "ops/install-native.ps1")
LEGACY = "pseudolife-memory"


def _desktop_server() -> str:
    """The entry name the native step writes (claude_desktop.rs ``SERVER``)."""
    source = (ROOT / "rust/shim/src/cli/installer/claude_desktop.rs").read_text(encoding="utf-8")
    return re.search(r'^pub\(super\) const SERVER: &str = "([^"]+)";$', source, re.M)[1]


def test_the_desktop_entry_is_named_apart_from_the_claude_code_server():
    server = _desktop_server()
    assert server == "pseudolife-desktop"
    sh = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8")
    ps = (ROOT / "ops/install-native.ps1").read_text(encoding="utf-8")
    # install-native.sh registers through register_client (claude mcp add);
    # install-native.ps1 calls claude mcp add itself.
    names = {"sh": set(re.findall(r"register_client claude \S+ [^\n]*?--scope user (\S+)", sh)),
             "ps1": set(re.findall(r"claude mcp add\b[^\n]*?--scope user (\S+)", ps))}
    assert names == {"sh": {LEGACY}, "ps1": {LEGACY}}
    assert all(server not in found for found in names.values())


def test_installers_name_the_desktop_entry_in_their_success_line():
    server = _desktop_server()
    for rel in INSTALLERS:
        lines = [line for line in (ROOT / rel).read_text(encoding="utf-8").splitlines()
                 if "Wired into Claude Desktop" in line]
        assert lines, rel
        assert all(server in line for line in lines), rel


def test_installers_pass_default_and_map_sources_by_environment_name_only():
    sh = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8")
    ps = (ROOT / "ops/install-native.ps1").read_text(encoding="utf-8")
    for text in (sh, ps):
        assert "--default-token-file" in text
        assert "--tokens-from-env" in text
        assert "PSEUDOLIFE_DESKTOP_TOKENS_SOURCE" in text
    assert 'PSEUDOLIFE_DESKTOP_TOKENS_SOURCE="$tokens_source"' in sh
    assert '$env:PSEUDOLIFE_DESKTOP_TOKENS_SOURCE = Get-DesktopTokensSource' in ps
