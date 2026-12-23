"""A local install sets up the clients of its own bank and leaves a client that
is connected to another bank as it is, in both native installers
(ops/install-native.*): the steps from the first write to a client up to its
token file, hook settings and closing report, with the native client built
from this checkout, in a disposable home.

The decision itself is tested in rust/shim/src/cli/installer/client_bank_tests.rs.
"""
from __future__ import annotations

import json
import os
import sys
from pathlib import Path

import pytest

from tests.client_credentials_fixture import read_token, write_token_file
from tests.installer_fragments import _bash_variants, _between
from tests import test_installer_board_token_native as sh
from tests import test_installer_board_token_ps_native as ps

HERE = "http://127.0.0.1:8765"
OTHER = "http://bank.example.com:8765"
NEW, OLD = "fixture-this-bank", "fixture-other-bank"
SCRIPTS = [*_bash_variants(), "powershell"]
PORTS = json.dumps({"8765/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8765"}]})


class Host:
    """A disposable home whose installer steps run in the given shell."""

    def __init__(self, script: str, tmp_path: Path):
        self.powershell = script == "powershell"
        self.shell = ps._PowerShell(tmp_path) if self.powershell else sh._Shell(script, tmp_path)
        self.home = self.shell.home
        self.env_file = tmp_path / ".env"
        self.env_file.write_text(f"PSEUDOLIFE_MCP_TOKEN={NEW}\n", encoding="utf-8")

    def install(self, *clients: str, requested: bool = True, url: str = ""):
        if self.powershell:
            getters = "\n".join(ps._function(name) for name in (
                "Get-EnvValue($name)", "Get-DesktopTokenSource", "Get-DesktopTokensSource"))
            names = ", ".join(f"'{client}'" for client in clients)
            body = (f"$DaemonUrl = '{url}'\n$envFile = '{ps._q(self.env_file)}'\n$clients = @({names})\n$Transport = 'shim'\n"
                    f"$requestedClients = {'$clients' if requested else '$null'}\n"
                    f"function docker {{ $global:LASTEXITCODE = 0; '{PORTS}' }}\n"
                    + getters + "\n"
                    + ps._block("bank address") + ps._block("client banks") + "$hookState = @{}\n"
                    "if ($clients -contains 'claude') { $hookState['claude'] = 'plugin' }\n"
                    + ps._block("client registration state") + ps._block("client token files")
                    + "\nWrite-Output \"CLIENTS=$($clients -join ' ')\"\n" + ps._block("left clients")
                    + ps._block("client setup result"))
        else:
            getters = (_between("ops/install-native.sh", "get_env() {", "\n") + "\n"
                       + _between("ops/install-native.sh", "desktop_token_source() {",
                                  "\nconfigure_codex_runtime_defaults()"))
            result = sh._block("client setup result")
            body = (f"DAEMON_URL='{url}'\nenv_file='{self.shell.path(self.env_file)}'\nCLIENTS='{' '.join(clients)}'\nTRANSPORT=shim\n"
                    f"REQUESTED_CLIENTS='{' '.join(clients) if requested else ''}'\n"
                    f"docker() {{ printf '%s\\n' '{PORTS}'; }}\n" + getters + "\n"
                    + sh._block("bank address") + sh._block("client banks")
                    + "HOOK_CLAUDE=''\ncase \" $CLIENTS \" in *' claude '*) HOOK_CLAUDE=plugin ;; esac\n"
                    + sh._block("client registration state") + sh._block("client token files")
                    + "printf 'CLIENTS=%s\\n' \"$CLIENTS\"\n" + sh._block("left clients") + result)
        # The Windows stress workflow supplies its candidate under the harness name.
        if candidate := os.environ.get("PSEUDOLIFE_RUST_BINARY"):
            setting = f"PSEUDOLIFE_NATIVE_TEST_BINARY='{Path(candidate).resolve().as_posix()}'\n"
            body = ("$env:" if self.powershell else "export ") + setting + body
        proc = self.shell.run(body)
        said = proc.stdout + proc.stderr
        leaked = [token for token in (NEW, OLD) if token in said]
        assert not leaked, "a token was printed"
        return proc, said

    def token(self, client: str) -> Path:
        return self.home / ".pseudolife-mcp" / f"{client}.token"

    def write(self, name: str, value: dict) -> Path:
        path = self.home / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value, indent=1), encoding="utf-8")
        return path

    def register(self, client: str, url: str | None, file: Path | None = None) -> Path:
        env = {"PSEUDOLIFE_MCP_TOKEN_FILE": str(file or self.token(client))}
        if url:
            env["PSEUDOLIFE_MCP_DAEMON_URL"] = url
        name = {"claude-code": ".claude.json", "gemini": ".gemini/settings.json"}[client]
        return self.write(name, {"mcpServers": {"pseudolife-memory": {"command": "pseudolife-mcp", "env": env}}})

    def files(self) -> dict[str, bytes]:
        """What the clients read; not PowerShell's cache, nor the private backups."""
        found = {path.relative_to(self.home).as_posix(): path for path in self.home.rglob("*") if path.is_file()}
        return {name: path.read_bytes() for name, path in found.items()
                if name.startswith((".claude", ".gemini", ".pseudolife-mcp")) and ".bak-" not in name}


@pytest.fixture(params=SCRIPTS, ids=lambda script: Path(script).parent.name or script)
def host(request, tmp_path):
    return Host(request.param, tmp_path)


def test_a_client_of_another_bank_stays_as_it_is_and_the_others_finish(host):
    for client in ("claude-code", "gemini"):
        write_token_file(host.token(client), OLD)
    host.register("gemini", OTHER)
    host.register("claude-code", HERE)
    before = host.files()
    proc, said = host.install("claude", "gemini")
    assert proc.returncode == 0, said
    after = host.files()
    kept = [name for name in before if "gemini" in name and after[name] == before[name]]
    assert len(kept) == 2, "Gemini CLI's registration and token file"
    line, = [line for line in said.splitlines() if OTHER in line]
    assert f"pseudolife-mcp connect {HERE} --read-code --client gemini" in line
    assert "pseudolife-mcp invite <new name>" in line
    assert "Left as it is        see its line above" in said
    assert "CLIENTS=claude\n" in proc.stdout.replace("\r", "")
    # Claude Code is this bank's: its file follows the bank's current token.
    refilled = read_token(host.token("claude-code")) == NEW
    assert refilled
    changed = {name for name in after if after[name] != before.get(name)}
    assert changed == {".pseudolife-mcp/claude-code.token", ".claude/settings.json"}
    # A second run has nothing left to write.
    proc, said = host.install("claude", "gemini")
    assert proc.returncode == 0, said
    same = host.files() == after
    assert same


def test_claude_desktop_with_two_logins_stays_and_the_others_finish(host):
    """Entries under its old and its new name, both for this bank."""
    for name, token in (("claude-desktop", OLD), ("own", "fixture-second")):
        write_token_file(host.token(name), token)
    entries = {name: {"command": "pseudolife-mcp", "env": {
        "PSEUDOLIFE_WRITER_ID": "claude-desktop", "PSEUDOLIFE_MCP_DAEMON_URL": HERE,
        "PSEUDOLIFE_MCP_TOKEN_FILE": str(host.token(file))}}
        for name, file in (("pseudolife-memory", "claude-desktop"), ("pseudolife-desktop", "own"))}
    env = host.shell.env
    folder = Path(env["APPDATA"] if os.name == "nt" else env["XDG_CONFIG_HOME"])
    if sys.platform == "darwin":
        folder = host.home / "Library/Application Support"
    config = host.write(str(folder / "Claude/claude_desktop_config.json"), {"mcpServers": entries})
    held = config.read_bytes(), host.files()
    proc, said = host.install("claude-desktop", "gemini")
    assert proc.returncode == 0, said
    after = host.files()
    same = config.read_bytes() == held[0] and all(after[name] == held[1][name] for name in held[1])
    assert same
    line, = [line for line in said.splitlines() if "two entries" in line]
    assert f"pseudolife-mcp connect {HERE} --read-code --client claude-desktop" in line
    assert "CLIENTS=gemini\n" in proc.stdout.replace("\r", "")
    assert set(after) - set(held[1]) == {".pseudolife-mcp/gemini.token"}


def test_the_hook_settings_of_a_client_of_another_bank_stay_too(host):
    write_token_file(host.token("claude-code"), OLD)
    host.register("claude-code", OTHER)
    host.write(".claude/settings.json", {"env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": OTHER, "PSEUDOLIFE_MCP_TOKEN_FILE": str(host.token("claude-code"))}})
    before = host.files()
    proc, said = host.install("claude")
    assert proc.returncode == 0, said
    same = host.files() == before
    assert same
    assert "CLIENTS=\n" in proc.stdout.replace("\r", "")


def test_one_token_file_that_another_client_uses_elsewhere_is_not_filled(host):
    write_token_file(host.token("claude-code"), OLD)
    host.register("gemini", OTHER, host.token("claude-code"))
    before = host.files()
    proc, said = host.install("claude")
    assert proc.returncode == 0, said
    same = host.files() == before
    assert same
    assert "Gemini CLI uses the token file" in said


def test_a_project_that_shares_an_entry_for_another_bank_is_named_first(host):
    """The entry takes its token file from Claude Code's own settings."""
    project = host.home / "work"
    host.write(".claude.json", {"projects": {str(project): {}}})
    entry = {"command": "pseudolife-mcp", "env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": OTHER, "PSEUDOLIFE_MCP_TOKEN_FILE": "${PSEUDOLIFE_MCP_TOKEN_FILE}"}}
    shared = host.write("work/.mcp.json", {"mcpServers": {"pseudolife-memory": entry}})
    before = host.files()
    proc, said = host.install("claude", "gemini")
    after = host.files()
    assert set(after) - set(before) == {".pseudolife-mcp/gemini.token"}
    assert proc.returncode == 0, said
    assert ".mcp.json" in said and "a token file of its own" in said
    # With a token file of its own the project no longer stands in the way.
    entry["env"]["PSEUDOLIFE_MCP_TOKEN_FILE"] = str(host.home / "work.token")
    shared.write_text(json.dumps({"mcpServers": {"pseudolife-memory": entry}}), encoding="utf-8")
    proc, said = host.install("claude", "gemini")
    assert proc.returncode == 0, said
    assert "CLIENTS=claude gemini\n" in proc.stdout.replace("\r", "")


def test_an_address_where_this_bank_does_not_answer_is_refused_first(host):
    """As an SSH tunnel's, given without --client-only."""
    tunnel = "http://127.0.0.1:9000"
    write_token_file(host.token("gemini"), OLD)
    host.register("gemini", tunnel)
    before = host.files()
    proc, said = host.install("claude", "gemini", url=tunnel)
    same = host.files() == before
    assert same
    assert proc.returncode == 1, said
    assert "--client-only" in said and "leave that address out" in said
    proc, said = host.install("claude", "gemini", url="http://localhost:8765")
    assert proc.returncode == 0, said
    assert "CLIENTS=claude\n" in proc.stdout.replace("\r", "")


@pytest.mark.parametrize("requested", [True, False])
def test_a_configuration_that_cannot_be_read_stops_that_client_only(host, requested):
    write_token_file(host.token("gemini"), OLD)
    settings = host.register("gemini", OTHER)
    settings.write_text("// mine\n" + settings.read_text(encoding="utf-8"), encoding="utf-8")
    before = host.files()
    proc, said = host.install("claude", "gemini", requested=requested)
    after = host.files()
    same = all(after[name] == before[name] for name in before)
    assert same
    assert proc.returncode == (5 if requested else 0), said
    assert "settings.json could not be read" in said
    written = read_token(host.token("claude-code")) == NEW
    assert written


def test_a_first_install_and_a_changed_token_fill_the_files(host):
    for token in ("fixture-first", NEW):
        host.env_file.write_text(f"PSEUDOLIFE_MCP_TOKEN={token}\n", encoding="utf-8")
        proc, said = host.install("claude", "gemini")
        assert proc.returncode == 0, said
        assert "CLIENTS=claude gemini\n" in proc.stdout.replace("\r", "")
        # Only a file that gets a new token has sessions to close.
        lines = [line for line in said.splitlines() if "is still open" in line]
        assert [line.split("'s ")[0] for line in lines] == (["Claude Code", "Gemini CLI"] if token == NEW else [])
        for client in ("claude-code", "gemini"):
            filled = read_token(host.token(client)) == token
            assert filled
            host.register(client, HERE if client == "gemini" else None)


def test_a_reinstall_after_the_registration_was_removed_goes_through(host):
    """`claude mcp remove` leaves the token file and the hook settings."""
    write_token_file(host.token("claude-code"), OLD)
    settings = host.write(".claude/settings.json", {"theme": "dark", "env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": OTHER, "PSEUDOLIFE_MCP_TOKEN_FILE": str(host.token("claude-code"))}})
    proc, said = host.install("claude")
    assert proc.returncode == 0, said
    assert "backup" in said and OTHER in said
    filled = read_token(host.token("claude-code")) == NEW
    assert filled
    data = json.loads(settings.read_text(encoding="utf-8"))
    assert data["theme"] == "dark"
    assert data["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] == HERE
    assert Path(data["env"]["PSEUDOLIFE_MCP_TOKEN_FILE"]).name == "claude-code.token"
