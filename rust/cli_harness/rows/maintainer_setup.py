"""CLI-MAINTAINER-SETUP: both real CLI arms, isolated file/HTTP/Docker seams.

The local cases perform real host writes. Docker cases use a disposable
program fixture and verify the installed CLI command plus restart order.
Only config serialization, validated backup names and the fixture daemon's
port in a command to run next are normalized.
"""
from __future__ import annotations

import base64
import dataclasses
import json
import os
import re
import shlex
import sys

from .. import core, normalize
from ..fixture_daemon import FixtureDaemon, json_body


ORIGINAL = ("memory:\n  preset: flat\n  nested: {flag: yes, octal: 017, label: 'on'}\n"
            "coordination:\n  enabled: false\n  maintainer:\n    maintainer_per_recipient_per_hour: 7\n")
CONFIGURED = ORIGINAL + "    rp_id: localhost\n    origin: http://localhost:8765\n"


def _daemon(auth=True, loaded=False):
    return lambda: FixtureDaemon({
        "/health": json_body({"status": "ok", "auth": auth}),
        "/api/maintainer": json_body({"rp_id": "localhost" if loaded else "",
                                      "origin": "http://localhost:8765" if loaded else "",
                                      "passkeys": [{"state": "active"}]}),
    })


def _setup(text=ORIGINAL):
    def setup(arm):
        arm.state["original"] = text.encode()
        (arm.home / "config.yaml").write_bytes(text.encode())
    return setup


def _with_cwd_decoy(setup):
    """``setup``, plus decoy ``docker`` and ``tailscale`` programs (exit 99
    if run) in the arm's working directory."""
    def wrapped(arm):
        setup(arm)
        for stem in ("docker", "tailscale"):
            if core.WINDOWS:
                (arm.cwd / f"{stem}.cmd").write_bytes(b"@exit /b 99\r\n")
            else:
                path = arm.cwd / stem
                path.write_bytes(b"#!/bin/sh\nexit 99\n")
                path.chmod(0o755)
    return wrapped


def _config_after(changed):
    def after(arm, obs):
        import yaml
        path = arm.home / "config.yaml"
        original = arm.state["original"]
        backups = list(arm.home.glob("config.yaml.*.bak"))
        if not changed:
            # The raw file snapshot compares the original bytes and absence
            # of backups. Leave unexpected writes visible to that comparison
            # so a consent-bypass change is reported as a mismatch.
            pass
        else:
            assert len(backups) == 1
            assert backups[0].read_bytes() == original
            before = yaml.safe_load(original)
            before["coordination"]["maintainer"].update(
                rp_id="localhost", origin="http://localhost:" + arm.daemon.url.rsplit(":", 1)[1])
            document = yaml.safe_load(path.read_bytes())
            assert document == before
            # Canonicalize only after checking the actual file, before the
            # generic URL normalizer can turn an unquoted YAML scalar into
            # a brace-delimited mapping.
            obs["setup_config_document"] = document
            obs["setup_backup"] = backups[0].name
        obs["setup_config_projection"] = changed
    return after


@normalize.rule("maintainer-setup-config-values")
def _config_values(obs):
    """Config YAML/JSON presentation is not an identity; all decoded values compare.

    The after hook first proves every unrelated value and the backup's exact
    original bytes. Only the one config's serialization and that backup's
    random basename change in comparison; output and exit codes stay exact.
    """
    if obs.get("setup_config_projection"):
        document = obs.pop("setup_config_document")
        # Generic normalization operates on file bytes, not this captured
        # decoded value. Apply its validated fixture URL substitution here.
        document["coordination"]["maintainer"]["origin"] = "{DAEMON}"
        obs["files"]["config.yaml"] = "file:" + base64.b64encode(
            json.dumps(document, sort_keys=True, ensure_ascii=True).encode()).decode()
    backup = obs.get("setup_backup")
    if backup:
        canonical = "config.yaml.original.bak"
        obs["files"][canonical] = obs["files"].pop(backup)
        if backup in obs.get("modes", {}):
            obs["modes"][canonical] = obs["modes"].pop(backup)
        for field in ("stdout", "stderr"):
            text = base64.b64decode(obs[field]).replace(backup.encode(), canonical.encode())
            obs[field] = base64.b64encode(text).decode()


@normalize.rule("maintainer-setup-port")
def _next_command_port(obs):
    """The command to run next names the port the case passed, which is the
    fixture daemon's per-arm port. Only ``--port`` with that whole number
    changes, so another port, or none, still shows."""
    port = (obs.get("daemon_url") or "").rsplit(":", 1)[-1]
    if not port.isdigit():
        return
    pattern = re.compile(rb"--port " + port.encode() + rb"(?![0-9])")
    for field in ("stdout", "stderr"):
        normalize._put(obs, field, pattern.sub(b"--port {DAEMON_PORT}", normalize._get(obs, field)))


# A fixture input, so goldens hold it tokenized: a recording drops
# daemon_url, after which this rule could not find the port.
normalize.RECORD_RULES.add("maintainer-setup-port")


_DOCKER = r'''import json, os, sys
from pathlib import Path
root = Path(os.environ['HOME'])
args = sys.argv[1:]
mode = os.environ['R1_SETUP_FIXTURE']
engine = os.environ.get('R1_SETUP_ENGINE', 'rust')
container = os.environ.get('R4_SETUP_CONTAINER', 'pseudolife-mcp-daemon')
if args[:3] == ['inspect', '-f', '{{.State.Running}}']:
    assert args[-1] == container, args
    if mode == 'missing':
        print('No such container', file=sys.stderr)
        raise SystemExit(1)
    print('false' if mode == 'stopped' else 'true')
    raise SystemExit(0)
if args[:2] == ['inspect', '-f']:
    assert args[2] == '{{index .Config.Labels "org.pseudolife.engine"}}'
    assert args[-1] == container, args
    print(engine if engine != 'unlabelled' else '<no value>')
    raise SystemExit(0)
if args == ['restart', container]:
    with (root / 'effects.jsonl').open('a') as out: out.write(json.dumps(['restart']) + '\n')
    if mode == 'restart-fails':
        print('fixture restart failure', file=sys.stderr)
        raise SystemExit(1)
    print(container)
    raise SystemExit(0)
assert args[0] == 'exec'
args = args[1:]
if args[:2] == ['-e', 'PSEUDOLIFE_DAEMON_EXEC=1']: args = args[2:]
if engine == 'rust':
    assert args[:4] == [container, 'pseudolife-mcp', 'maintainer', 'setup'], args
    args = args[4:]
else:
    assert args[:4] == [container, 'python', '-m', 'pseudolife_memory.maintainer_setup'], args
    args = ['--host-' + args[4], *args[5:]]
with (root / 'effects.jsonl').open('a') as out: out.write(json.dumps(args) + '\n')
configured = mode in ('active', 'pending', 'restart-retry') or (root / 'written').exists()
if args == ['--host-state']:
    if mode == 'unreadable':
        print('unreadable')
        raise SystemExit(0)
    keys = [{'prefix': 'fixture-key1', 'label': 'fixture', 'state': 'active'}] if mode in ('active', 'restart-retry') else []
    if mode == 'pending': keys = [{'prefix': 'fixture-key1', 'label': 'fixture', 'state': 'pending'}]
    print(json.dumps({'config_path': str(root / 'config.yaml'),
          'rp_id': 'localhost' if configured else '',
          'origin': 'http://localhost:8765' if configured else '',
          'problem': None if configured else 'unset', 'keys': keys, 'keys_error': None}))
    raise SystemExit(0)
assert len(args) == 3 and args[0] == '--host-write', args
(root / 'written').write_text(json.dumps(args[1:]))
print(json.dumps({'config_path': str(root / 'config.yaml'), 'backup': None}))
'''


def _docker_setup(arm):
    script = arm.home / "fixture_docker.py"
    script.write_text(_DOCKER, encoding="utf-8")
    if core.WINDOWS:
        wrapper = f'@echo off\r\n"{sys.executable}" "{script}" %*\r\nexit /b %errorlevel%\r\n'
    else:
        wrapper = f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(script))} "$@"\n'
    path = arm.home / ("fixture_docker.cmd" if core.WINDOWS else "fixture_docker.sh")
    path.write_bytes(wrapper.encode())
    path.chmod(0o700)
    arm.state["inputs"] = {script.name: script.read_bytes(), path.name: path.read_bytes()}


def _docker_after(expected):
    def after(arm, obs):
        effects = arm.home / "effects.jsonl"
        calls = [json.loads(v) for v in effects.read_text().splitlines()] if effects.exists() else []
        assert [v[0] for v in calls] == expected, calls
        # Each actual invocation was asserted by the fake executable before it
        # recorded a logical effect; the wrong engine's helper fails there.
        for name, data in arm.state["inputs"].items():
            path = arm.home / name
            assert path.read_bytes() == data
            path.unlink()
    return after


def cases():
    env = {"PATH": "{HOME}/empty-bin", "PSEUDOLIFE_MCP_CONFIG": "{HOME}/config.yaml",
           "PSEUDOLIFE_MCP_DATA_DIR": "{HOME}/data", "PSEUDOLIFE_MCP_DATABASE_URL": None,
           "PSEUDOLIFE_MCP_TOKEN": None, "PSEUDOLIFE_MCP_TOKEN_FILE": None}
    base = ["maintainer", "setup", "--local", "--port", "{DAEMON_PORT}"]
    result = [
        core.Case("setup-help", ["maintainer", "setup", "--help"]),
        core.Case("setup-tokenless-refuses", base + ["--yes"], env=dict(env), daemon=_daemon(False),
                  setup=_setup(), after=_config_after(False), programs=("docker", "tailscale")),
        core.Case("setup-noninteractive-consent", base, env=dict(env), daemon=_daemon(),
                  setup=_setup(), after=_config_after(False), programs=("docker", "tailscale")),
        core.Case("setup-local-write-and-restart-instruction", base + ["--yes"], env=dict(env), daemon=_daemon(),
                  setup=_setup(), after=_config_after(True), rules=("maintainer-setup-config-values",), programs=("docker", "tailscale")),
        core.Case("setup-replaces-invalid-name-keeps-cap", base + ["--yes"], env=dict(env), daemon=_daemon(),
                  setup=_setup(ORIGINAL + "    rp_id: UPPER.invalid\n    origin: https://UPPER.invalid\n"),
                  after=_config_after(True), rules=("maintainer-setup-config-values",), programs=("docker", "tailscale")),
        core.Case("setup-check-unset", ["maintainer", "setup", "--check"], env=dict(env),
                  setup=_setup(), after=_config_after(False), programs=("docker",)),
        core.Case("setup-check-unreadable-keys", ["maintainer", "setup", "--check"], env=dict(env),
                  setup=_setup(CONFIGURED), after=_config_after(False), programs=("docker",)),
        # docker is looked for only in absolute PATH directories: a decoy in
        # the working directory (exit 99 if run), reached through an empty or
        # "." entry, is not found, so both arms take the local tier.
        core.Case("setup-check-docker-in-cwd-not-found", ["maintainer", "setup", "--check"],
                  env=dict(env, PATH=os.pathsep.join(["", ".", "{HOME}/empty-bin"])),
                  setup=_with_cwd_decoy(_setup()), after=_config_after(False),
                  programs=("docker", "tailscale")),
    ]
    for name, cap in [("negative", "-1"), ("boolean", "true"), ("fraction", "1.5"),
                      ("string", "'7'"), ("null", "null")]:
        original = ("coordination:\n  maintainer:\n"
                    f"    maintainer_per_recipient_per_hour: {cap}\n")
        result.append(core.Case("setup-invalid-cap-" + name, base + ["--yes"], env=dict(env),
                                daemon=_daemon(), setup=_setup(original), after=_config_after(False),
                                programs=("docker", "tailscale")))
    for engine in ("rust", "python", "unlabelled"):
        for mode, extra, expected in [
            ("active", ["--check"], ["--host-state"]),
            ("pending", ["--check"], ["--host-state"]),
            ("stopped", ["--yes"], []),
            ("fresh", ["--yes"], ["--host-state", "--host-write", "restart"]),
            ("restart-fails", ["--yes"], ["--host-state", "--host-write", "restart"]),
            ("restart-retry", ["--yes"], ["--host-state", "restart"]),
        ]:
            docker_env = dict(env, PSEUDOLIFE_DOCKER="{HOME}/fixture_docker." + ("cmd" if core.WINDOWS else "sh"),
                              R1_SETUP_FIXTURE=mode, R1_SETUP_ENGINE=engine)
            if mode == "restart-retry":
                docker_env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-console-token"
            result.append(core.Case("setup-" + engine + "-image-" + mode, base + extra, env=docker_env, daemon=_daemon(),
                                    setup=_docker_setup, after=_docker_after(expected), programs=("docker", "tailscale")))
    for engine in ("rust", "python", "unlabelled"):
        for mode, extra, expected in [
            ("active", ["--check"], ["--host-state"]),
            ("pending", ["--check"], ["--host-state"]),
            ("unreadable", ["--check"], ["--host-state"]),
            ("missing", ["--check"], []),
            ("fresh", ["--yes"], ["--host-state", "--host-write", "restart"]),
        ]:
            docker_env = dict(env, PSEUDOLIFE_DOCKER="{HOME}/fixture_docker." + ("cmd" if core.WINDOWS else "sh"),
                              R1_SETUP_FIXTURE=mode, R1_SETUP_ENGINE=engine,
                              R4_SETUP_CONTAINER="second-project-daemon")
            result.append(core.Case("setup-scoped-" + engine + "-" + mode,
                                    base + ["--container", "second-project-daemon"] + extra,
                                    env=docker_env, daemon=_daemon(), setup=_docker_setup,
                                    after=_docker_after(expected), programs=("docker", "tailscale")))
    return [dataclasses.replace(case, rules=(*case.rules, "maintainer-setup-port")) for case in result]
