"""Codex credential bootstrap (ops/setup-codex-hooks.py's
``configure_credential_file``) preserves configuration, and the daemon's
coordination route keeps its authenticated readiness boundary.

The installers run the native client's ``installer codex-credentials`` step
instead (rust/shim/tests/setup_codex.rs); this helper stays until the
package is deleted.
"""
import importlib.util
import json
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "codex_hook_setup_credentials", ROOT / "ops/setup-codex-hooks.py")
hooks = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hooks)


class Client:
    def __init__(self, home):
        self.calls = []
        self.config = {"config": {"mcp_servers": {"pseudolife-memory": {
            "command": "python", "args": ["-m", "pseudolife_memory.cli"],
            "env": {"PSEUDOLIFE_MCP_TOKEN": "private-fixture", "UNRELATED": "keep"}}}},
            "layers": [{"name": {"type": "user", "file": str(home / "config.toml")},
                        "version": "version-a"}]}
        self.config["layers"][0]["config"] = json.loads(json.dumps(
            self.config["config"]))

    def rpc(self, method, params):
        self.calls.append((method, params))
        if method == "config/batchWrite":
            server_path = hooks.dotted("mcp_servers", "pseudolife-memory")
            env_path = server_path + "." + hooks.dotted("env")
            for edit in params["edits"]:
                key_path = edit["keyPath"]
                key = key_path.split('.')[-1].strip('"')
                for config in (self.config["config"], self.config["layers"][0]["config"]):
                    server = config["mcp_servers"]["pseudolife-memory"]
                    if key_path == server_path:
                        config["mcp_servers"]["pseudolife-memory"] = json.loads(
                            json.dumps(edit["value"]))
                    elif key_path == env_path:
                        server["env"] = json.loads(json.dumps(edit["value"]))
                    elif key_path.startswith(env_path + "."):
                        server["env"][key] = edit["value"]
                    elif key_path.startswith(server_path + "."):
                        server[key] = edit["value"]
        return self.config if method == "config/read" else {}


def test_credential_bootstrap_migrates_literal_with_scoped_cas(tmp_path, monkeypatch):
    monkeypatch.delenv("PSEUDOLIFE_MCP_TOKEN_FILE", raising=False)
    config = tmp_path / "config.toml"
    config.write_text("# user's unrelated config\n")
    client = Client(tmp_path)
    result = hooks.configure_credential_file(client, tmp_path, tmp_path)
    assert result["credential_file_configured"]
    assert result["migrated_literal"]
    assert "private-fixture" not in json.dumps(result)
    env = client.config["config"]["mcp_servers"]["pseudolife-memory"]["env"]
    assert env["UNRELATED"] == "keep"
    assert "PSEUDOLIFE_MCP_TOKEN" not in env
    token_file = Path(env["PSEUDOLIFE_MCP_TOKEN_FILE"])
    assert token_file == tmp_path / "pseudolife" / "token"
    assert hooks.CredentialProvider(path=token_file).snapshot().token == "private-fixture"
    edit = next(params for method, params in client.calls if method == "config/batchWrite")
    assert edit["expectedVersion"] == "version-a"
    assert edit["edits"][0]["keyPath"] == hooks.dotted(
        "mcp_servers", "pseudolife-memory", "env")
    assert Path(result["backup"]).read_text() == config.read_text()
    connection = json.loads((tmp_path / "pseudolife" / "connection.json").read_text())
    assert connection == hooks._connection_values(
        "http://127.0.0.1:8765", token_file)
    assert "private-fixture" not in json.dumps(connection)


def test_credential_bootstrap_reuses_valid_file_on_rerun(tmp_path):
    config = tmp_path / "config.toml"
    config.write_text("# config\n")
    client = Client(tmp_path)
    first = hooks.configure_credential_file(client, tmp_path, tmp_path)
    token_file = Path(client.config["config"]["mcp_servers"]["pseudolife-memory"]["env"][
        "PSEUDOLIFE_MCP_TOKEN_FILE"])
    identity = token_file.stat().st_ino
    client.calls.clear()
    second = hooks.configure_credential_file(client, tmp_path, tmp_path)
    assert first["credential_file_configured"] and second["credential_file_configured"]
    assert token_file.stat().st_ino == identity
    assert all(method != "config/batchWrite" for method, _ in client.calls)


def test_configured_bad_credential_file_never_falls_back_to_literal(tmp_path, monkeypatch):
    client = Client(tmp_path)
    env = client.config["config"]["mcp_servers"]["pseudolife-memory"]["env"]
    env["PSEUDOLIFE_MCP_TOKEN_FILE"] = str(tmp_path / "missing")
    client.config["layers"][0]["config"]["mcp_servers"][
        "pseudolife-memory"]["env"]["PSEUDOLIFE_MCP_TOKEN_FILE"] = str(tmp_path / "missing")
    monkeypatch.setenv("PSEUDOLIFE_MCP_TOKEN", "environment-fallback")
    with pytest.raises(hooks.SetupError, match="credential file"):
        hooks.configure_credential_file(client, tmp_path, tmp_path)
    assert all(method != "config/batchWrite" for method, _ in client.calls)


def test_server_literal_precedes_unforwarded_ambient_file(tmp_path, monkeypatch):
    ambient = tmp_path / "ambient"
    hooks._write_token_file(ambient, "ambient-token")
    monkeypatch.setenv("PSEUDOLIFE_MCP_TOKEN_FILE", str(ambient))
    client = Client(tmp_path)
    result = hooks.configure_credential_file(client, tmp_path, tmp_path)
    configured = Path(result["credential_file_path"])
    assert configured == tmp_path / "pseudolife" / "token"
    assert hooks.CredentialProvider(path=configured).snapshot().token == "private-fixture"
    assert result["daemon_url"] == "http://127.0.0.1:8765"


def test_existing_server_ignores_unforwarded_ambient_url(tmp_path, monkeypatch):
    monkeypatch.delenv("PSEUDOLIFE_MCP_TOKEN_FILE", raising=False)
    monkeypatch.setenv("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9999")
    client = Client(tmp_path)
    result = hooks.configure_credential_file(client, tmp_path, tmp_path)
    assert result["daemon_url"] == "http://127.0.0.1:8765"


@pytest.mark.parametrize("installer_token", [None, "installer-fixture"])
def test_existing_server_preserves_explicitly_forwarded_credential_source(
        tmp_path, monkeypatch, installer_token):
    ambient = tmp_path / "forwarded-token"
    hooks._write_token_file(ambient, "forwarded-fixture")
    monkeypatch.setenv("PSEUDOLIFE_MCP_TOKEN_FILE", str(ambient))
    monkeypatch.setenv("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9876")
    client = Client(tmp_path)
    for config in (client.config["config"], client.config["layers"][0]["config"]):
        server = config["mcp_servers"]["pseudolife-memory"]
        server["env"].pop("PSEUDOLIFE_MCP_TOKEN")
        server["env_vars"] = ["PSEUDOLIFE_MCP_TOKEN_FILE",
                              "PSEUDOLIFE_MCP_DAEMON_URL"]

    installer_connection = (("http://127.0.0.1:9876", installer_token)
                            if installer_token else None)
    result = hooks.configure_credential_file(
        client, tmp_path, tmp_path, installer_connection=installer_connection)

    assert result["credential_file_configured"]
    assert Path(result["credential_file_path"]) == ambient
    server = client.config["config"]["mcp_servers"]["pseudolife-memory"]
    assert server["env_vars"] == ["PSEUDOLIFE_MCP_TOKEN_FILE",
                                  "PSEUDOLIFE_MCP_DAEMON_URL"]
    assert server["env"]["PSEUDOLIFE_MCP_TOKEN_FILE"] == str(ambient)


def test_installer_credential_repairs_matching_existing_tokenless_server(
        tmp_path, monkeypatch):
    client = Client(tmp_path)
    for config in (client.config["config"], client.config["layers"][0]["config"]):
        env = config["mcp_servers"]["pseudolife-memory"]["env"]
        env.pop("PSEUDOLIFE_MCP_TOKEN")
        env["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:8765"
    monkeypatch.setattr(hooks, "installer_credential_valid",
                        lambda url, token: url == "http://127.0.0.1:8765"
                        and token == "installer-fixture")
    result = hooks.configure_credential_file(
        client, tmp_path, tmp_path,
        installer_connection=("http://127.0.0.1:8765", "installer-fixture"))
    configured = Path(result["credential_file_path"])
    assert result["credential_file_configured"]
    assert hooks.CredentialProvider(path=configured).snapshot().token == "installer-fixture"
    assert client.config["config"]["mcp_servers"]["pseudolife-memory"]["env"][
        "PSEUDOLIFE_MCP_TOKEN_FILE"] == str(configured)


def test_fresh_installer_connection_precedes_conflicting_ambient_pair(
        tmp_path, monkeypatch):
    ambient = tmp_path / "ambient-token"
    hooks._write_token_file(ambient, "ambient-fixture")
    monkeypatch.setenv("PSEUDOLIFE_MCP_TOKEN_FILE", str(ambient))
    monkeypatch.setenv("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9876")
    client = Client(tmp_path)
    client.config["config"]["mcp_servers"] = {}
    client.config["layers"][0]["config"]["mcp_servers"] = {}
    monkeypatch.setattr(
        hooks, "installer_credential_valid",
        lambda url, token: url == "http://127.0.0.1:8765"
        and token == "installer-fixture")
    result = hooks.configure_credential_file(
        client, tmp_path, tmp_path,
        installer_connection=("http://127.0.0.1:8765", "installer-fixture"))
    configured = Path(result["credential_file_path"])
    assert result["daemon_url"] == "http://127.0.0.1:8765"
    assert configured != ambient
    assert hooks.CredentialProvider(path=configured).snapshot().token == "installer-fixture"


def test_fresh_installer_tokenless_connection_records_selected_origin(
        tmp_path, monkeypatch):
    ambient = tmp_path / "ambient-token"
    hooks._write_token_file(ambient, "ambient-fixture")
    monkeypatch.setenv("PSEUDOLIFE_MCP_TOKEN_FILE", str(ambient))
    monkeypatch.setenv("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9876")
    client = Client(tmp_path)
    client.config["config"]["mcp_servers"] = {}
    client.config["layers"][0]["config"]["mcp_servers"] = {}

    result = hooks.configure_credential_file(
        client, tmp_path, tmp_path,
        installer_connection=("http://127.0.0.1:8765", None))

    assert result["credential_file_configured"] is False
    assert result["connection_configured"] is True
    assert result["daemon_url"] == "http://127.0.0.1:8765"
    connection = json.loads((tmp_path / "pseudolife" / "connection.json").read_text())
    assert connection == hooks._connection_values("http://127.0.0.1:8765")
    assert connection["token_file"] == ""


def test_installer_credential_never_overrides_project_credential(tmp_path, monkeypatch):
    client = Client(tmp_path)
    user_env = client.config["layers"][0]["config"]["mcp_servers"][
        "pseudolife-memory"]["env"]
    user_env.pop("PSEUDOLIFE_MCP_TOKEN")
    effective_env = client.config["config"]["mcp_servers"]["pseudolife-memory"]["env"]
    effective_env["PSEUDOLIFE_MCP_TOKEN"] = "project-fixture"
    monkeypatch.setattr(hooks, "installer_credential_valid",
                        lambda *args: pytest.fail("project credential must retain precedence"))
    with pytest.raises(hooks.SetupError, match="another Codex configuration layer"):
        hooks.configure_credential_file(
            client, tmp_path, tmp_path,
            installer_connection=("http://127.0.0.1:8765", "installer-fixture"))
    assert all(method != "config/batchWrite" for method, _ in client.calls)
    assert not (tmp_path / "pseudolife").exists()


@pytest.mark.parametrize("installer_url,accepted,message", [
    ("http://127.0.0.1:9876", True, "does not match"),
    ("http://127.0.0.1:8765", False, "was not accepted"),
])
def test_installer_credential_requires_matching_authenticated_origin(
        tmp_path, monkeypatch, installer_url, accepted, message):
    client = Client(tmp_path)
    for config in (client.config["config"], client.config["layers"][0]["config"]):
        config["mcp_servers"]["pseudolife-memory"]["env"].pop(
            "PSEUDOLIFE_MCP_TOKEN")
    calls = []
    monkeypatch.setattr(
        hooks, "installer_credential_valid",
        lambda url, token: calls.append((url, token == "installer-fixture")) or accepted)
    with pytest.raises(hooks.SetupError, match=message):
        hooks.configure_credential_file(
            client, tmp_path, tmp_path,
            installer_connection=(installer_url, "installer-fixture"))
    assert calls == ([] if installer_url.endswith(":9876") else [
        ("http://127.0.0.1:8765", True)])
    assert all(method != "config/batchWrite" for method, _ in client.calls)
    assert not (tmp_path / "pseudolife").exists()


def test_credential_migration_never_flattens_project_or_managed_env(tmp_path, monkeypatch):
    monkeypatch.delenv("PSEUDOLIFE_MCP_TOKEN_FILE", raising=False)
    config_path = tmp_path / "config.toml"
    config_path.write_text("# user config\n")
    user_server = {"command": "python", "args": ["-m", "pseudolife_memory.cli"],
                   "env": {"PSEUDOLIFE_MCP_TOKEN": "user-token", "USER_KEEP": "yes"}}
    effective_server = {**user_server, "env": {
        **user_server["env"], "MANAGED_ONLY": "managed", "PROJECT_ONLY": "project"}}
    state = {"user": user_server["env"].copy()}

    class LayeredClient:
        def __init__(self):
            self.writes = []
        def rpc(self, method, params):
            if method == "config/batchWrite":
                self.writes.append(params)
                state["user"] = params["edits"][0]["value"]
                return {}
            effective = {**effective_server, "env": {
                "MANAGED_ONLY": "managed", "PROJECT_ONLY": "project", **state["user"]}}
            return {"config": {"mcp_servers": {"pseudolife-memory": effective}},
                    "layers": [{"name": {"type": "user", "file": str(config_path),
                                         "profile": None},
                                "version": "layer-version",
                                "config": {"mcp_servers": {
                                    "pseudolife-memory": {**user_server,
                                                         "env": state["user"]}}}}]}

    client = LayeredClient()
    hooks.configure_credential_file(client, tmp_path, tmp_path)
    written = client.writes[0]["edits"][0]["value"]
    assert written["USER_KEEP"] == "yes"
    assert "MANAGED_ONLY" not in written and "PROJECT_ONLY" not in written


def test_tokenless_credential_bootstrap_is_valid(tmp_path, monkeypatch):
    client = Client(tmp_path)
    client.config["config"]["mcp_servers"]["pseudolife-memory"]["env"].pop(
        "PSEUDOLIFE_MCP_TOKEN")
    client.config["layers"][0]["config"]["mcp_servers"][
        "pseudolife-memory"]["env"].pop("PSEUDOLIFE_MCP_TOKEN")
    monkeypatch.delenv("PSEUDOLIFE_MCP_TOKEN", raising=False)
    monkeypatch.delenv("PSEUDOLIFE_MCP_TOKEN_FILE", raising=False)
    result = hooks.configure_credential_file(client, tmp_path, tmp_path)
    assert result == {"credential_file_configured": False,
                      "credential_file_path": "", "daemon_url": None,
                      "connection_configured": False,
                      "migrated_literal": False, "backup": None,
                      "connection_backup": None}
    assert all(method != "config/batchWrite" for method, _ in client.calls)


def test_coordination_route_exposes_authenticated_readiness_boundary():
    from pseudolife_memory.web.api import build_console_app
    from pseudolife_memory.web.fixtures import FixtureService
    from tests.asgi_helpers import call, stub_mcp

    service = FixtureService()
    service.config.coordination.enabled = True
    service.config.coordination.allowed_principals = ["agent-user"]
    app = build_console_app(stub_mcp, None, lambda: {}, service, token_map={
        "fixture-secret": "agent-user", "denied-secret": "denied-user"})

    def headers(token):
        return [(b"authorization", ("Bearer " + token).encode()),
                (b"content-type", b"application/json")]
    status, body = call(app, "POST", "/api/coordination/agents", body=b"{}", headers=[
        (b"authorization", b"Bearer fixture-secret"),
        (b"content-type", b"application/json")])
    assert status == 401
    assert json.loads(body) == {"error": "instance_authentication_required"}
    status, body = call(app, "POST", "/api/coordination/agents", body=b"{}",
                        headers=headers("bad-secret"))
    assert status == 401 and json.loads(body)["error"] == "unauthorized"
    status, body = call(app, "POST", "/api/coordination/agents", body=b"{}",
                        headers=headers("denied-secret"))
    assert status == 403 and json.loads(body)["error"] == "principal_not_allowed"
