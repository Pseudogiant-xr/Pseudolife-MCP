"""Opt-in Linux transaction against an isolated Docker-in-Docker fixture.

Use a fresh disposable Docker engine as in ops/acceptance/installer_postgres_dind.sh.
Set PL_RETURN_DIND to its fixture directory, containing id (outer container ID),
run/docker.sock (the inner socket), checkout (the 0.31.0 checkout with a running
checkout-selected Rust daemon, PostgreSQL, a synthetic bearer and a custom port)
and home (HOME, with a fresh data directory and installed released 0.31.0
launcher and runtimes). Run from checkout with this launcher's bin first on
PATH, PSEUDOLIFE_SHIM_LAUNCHER, PSEUDOLIFE_SHIM_RUNTIMES, PSEUDOLIFE_MCP_DATA_DIR,
PSEUDOLIFE_MCP_DAEMON_URL, DOCKER_HOST and PSEUDOLIFE_UPDATE_TEST_BINARY set.
Use runtime install with the published archive and SHA256SUMS for the initial
launcher. Only the successor is packaged locally. This test replaces the
fixture daemon and adds a sentinel to its disposable database.
"""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import urllib.request
import uuid

import pytest


def _call(*args):
    return subprocess.check_output(args, encoding="utf-8", timeout=150).strip()


def _inspect(service):
    return json.loads(_call("docker", "inspect", "pseudolife-mcp-" + service))[0]


def _sql(sql):
    return _call("docker", "exec", "pseudolife-mcp-postgres", "psql", "-X", "-v", "ON_ERROR_STOP=1",
                 "-U", "pseudolife", "-d", "pseudolife_memory", "-Atc", sql)


def _bank(table):
    pg = _inspect("postgres")
    daemon = _inspect("daemon")
    volumes = [(m["Destination"], m["Name"]) for container in (pg, daemon)
               for m in container["Mounts"] if m["Destination"] in ("/data", "/var/lib/postgresql")]
    assert len(volumes) == 2
    return (pg["Id"], pg["Image"], volumes, _sql("SELECT system_identifier FROM pg_control_system()"),
            _sql(f"SELECT value FROM {table}"))


def _update(*args):
    result = subprocess.run(["pseudolife-mcp", "update", "--json", *args], capture_output=True,
                            encoding="utf-8", timeout=300)
    return result.returncode, json.loads(result.stdout)


def _verify(kind, accepted, url, token):
    daemon = _inspect("daemon")
    labels = daemon["Config"]["Labels"]
    assert daemon["State"]["Running"] and labels["org.pseudolife.engine"] == "rust"
    assert ("org.pseudolife.checkout" in labels) == (kind == "checkout")
    assert ("org.pseudolife.release" in labels) == (kind == "release")
    selection = Path("data/update-engine/docker-compose.engine.json") if kind == "checkout" else accepted
    service = json.loads(selection.read_text(encoding="utf-8"))["services"]["pseudolife-daemon"]
    assert labels["org.pseudolife.activation"] == service["labels"]["org.pseudolife.activation"]
    if kind == "release":
        assert labels["org.pseudolife.release"] == "0.31.0"
        assert service["image"].endswith("@sha256:957b805d46042abf87ba0fc706855346514d02562cfdabf5fd235726dbdbd051")
        assert daemon["Image"] == _call("docker", "image", "inspect", "-f", "{{.Id}}", service["image"])
    with urllib.request.urlopen(url + "/health", timeout=5) as response:
        health = json.load(response)
    assert health["build"]["source"] == kind and health["version"] == "0.31.0"
    assert health["build"]["git_sha"] == "af79e5131a358d6f183fdf3081c56d25d0279670"
    request = urllib.request.Request(url + "/api/facts?limit=1", headers={"Authorization": "Bearer " + token})
    with urllib.request.urlopen(request, timeout=10) as response:
        assert isinstance(json.load(response)["entries"], list)
    detected = _call("pseudolife-mcp", "installer", "engine", "detect", "--repo", str(Path.cwd()))
    assert detected == ("rust-checkout" if kind == "checkout" else "rust")


def _refresh(launcher, directory, monkeypatch):
    path = Path(__file__).resolve().parents[1] / "ci/release_assets.py"
    spec = importlib.util.spec_from_file_location("release_assets", path)
    assets = importlib.util.module_from_spec(spec)
    monkeypatch.syspath_prepend(str(path.parent))
    monkeypatch.setitem(sys.modules, spec.name, assets)
    spec.loader.exec_module(assets)
    candidate = Path(os.environ["PSEUDOLIFE_UPDATE_TEST_BINARY"])
    archive = assets.package(candidate, "0.31.0", "x86_64-unknown-linux-gnu", directory)
    sums = directory / "SHA256SUMS"
    sums.write_text(hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name + "\n")
    _call("pseudolife-mcp", "runtime", "install", "--archive", archive, "--sha256sums", sums, "--version", "0.31.0")
    assert hashlib.sha256(candidate.read_bytes()).digest() == hashlib.sha256(launcher.read_bytes()).digest()
    assert "--return-to-release" in _call("pseudolife-mcp", "update", "--help")


@pytest.mark.skipif(not os.environ.get("PL_RETURN_DIND"), reason="requires disposable Linux Docker-in-Docker")
def test_installed_checkout_to_published_and_back(tmp_path, monkeypatch):
    root = Path(os.environ["PL_RETURN_DIND"]).resolve(strict=True)
    if (sys.platform != "linux" or Path.cwd() != root / "checkout"
            or os.environ["DOCKER_HOST"] != "unix://" + str(root / "run/docker.sock")
            or _call("docker", "info", "--format", "{{.Name}}") != (root / "id").read_text().strip()[:12]):
        pytest.fail("expected the isolated checkout and its private Docker engine")
    launcher = Path(shutil.which("pseudolife-mcp")).resolve(strict=True)
    data = Path(os.environ["PSEUDOLIFE_MCP_DATA_DIR"])
    url = os.environ["PSEUDOLIFE_MCP_DAEMON_URL"]
    for path in (launcher, data, Path(os.environ["PSEUDOLIFE_SHIM_LAUNCHER"]),
                 Path(os.environ["PSEUDOLIFE_SHIM_RUNTIMES"])):
        if not path.resolve().is_relative_to(root / "home"):
            pytest.fail("use only fixture paths")
    if not url.startswith("http://127.0.0.1:") or not url.rpartition(":")[2].isdigit() or url.endswith(":8765"):
        pytest.fail("use the fixture's custom loopback port")
    token = next(v.partition("=")[2] for v in _inspect("daemon")["Config"]["Env"]
                 if v.startswith("PSEUDOLIFE_MCP_TOKEN="))
    accepted = data / "update-engine/docker-compose.release-accepted.json"
    assert not accepted.exists()
    # Extracted from the published x86_64 Linux archive after checking SHA256SUMS.
    assert hashlib.sha256(launcher.read_bytes()).hexdigest() == (
        "4e95c1ea72383165b5d28949c67f98029bda061b70d431d9ee890df3b38d928d")
    assert _call("pseudolife-mcp", "--version").startswith("pseudolife-mcp 0.31.0")
    assert "--return-to-release" not in _call("pseudolife-mcp", "update", "--help")
    _verify("checkout", accepted, url, token)
    table = "return_test_" + uuid.uuid4().hex
    _sql(f"CREATE TABLE {table} (value text); INSERT INTO {table} VALUES ('retained')")
    original = _bank(table)
    assert original[-1] == "retained"
    code, report = _update("--tag", "0.31.0")
    assert code == 2 and "this host selected a checkout engine" in str(report["steps"])
    print("RED installed 0.31.0 PATH exit 2")
    old_path = os.environ["PATH"]
    _refresh(launcher, tmp_path, monkeypatch)
    assert old_path == os.environ["PATH"] and Path(shutil.which("pseudolife-mcp")).resolve() == launcher
    args = ["--return-to-release", "--tag", "0.31.0"]
    for attempt in range(2):
        code, report = _update(*args)
        assert code == 0
        _verify("release", accepted, url, token)
        assert original == _bank(table)
        rollback = report["rollback"]
        assert all(Path(rollback["backup"][key]).stat().st_size for key in ("dump", "state_archive"))
        assert _call("docker", "image", "inspect", "-f", "{{.Id}}", rollback["tag"]) == rollback["image_id"]
        if not attempt:
            subprocess.run(["/bin/sh", "-ec", "\n".join(rollback["commands"])], check=True, timeout=180)
            _verify("checkout", accepted, url, token)
            assert original == _bank(table)
    code, report = _update()
    assert report["mode"] == "release" and code == 0
    assert original[2:] == _bank(table)[2:]
    print("GREEN release, rollback, retry, plain update release 0")
