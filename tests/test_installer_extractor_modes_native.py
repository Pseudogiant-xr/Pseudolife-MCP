"""Executable contracts for the native installer's (ops/install-native.sh)
extractor modes.

The modes are named after the extractor family, not the model that was
current when they were written: sidecar, claude-only / claude-fallback,
openai-only / openai-fallback, and endpoint / endpoint-fallback (any
OpenAI-compatible server the operator names). The earlier spellings are
accepted as deprecated aliases. Blocks run extracted from
ops/install-native.sh with stub CLIs in a disposable home; a whole-installer
run stages a local fake release, never a download.
"""
from __future__ import annotations

from pathlib import Path
import re
import subprocess

import pytest

from tests.user_path_guard import user_path_unchanged

from rust.ci import release_version
from tests import installer_sandbox
from tests import native_client_stub as native_stub
from tests.installer_fragments import needs_you
from tests.native_helper_standin import require_native_binary
from tests.test_installer_client_only_native import BASH, ROOT, _Shell, _q, _stub

INSTALL = ROOT / "ops" / "install-native.sh"
ALIASES = {"sonnet-only": "claude-only", "sonnet-fallback": "claude-fallback",
           "codex-only": "openai-only", "codex-fallback": "openai-fallback"}
MODES = ("sidecar", "claude-only", "claude-fallback", "openai-only", "openai-fallback",
         "endpoint", "endpoint-fallback")


def _block(name: str) -> str:
    text = INSTALL.read_text(encoding="utf-8")
    assert f"# >>> {name} >>>\n" in text, f"install-native.sh has no '{name}' marker block"
    return text.split(f"# >>> {name} >>>\n", 1)[1].split(f"# <<< {name} <<<", 1)[0]


def _release_env(shell: _Shell) -> dict[str, str]:
    """A local fake release of this checkout's version: the whole installer
    stages the native client before it reads the client-only flags."""
    version = release_version.read(ROOT)
    env = native_stub.write_release(shell.tmp / "release", version, "exit 0\n")
    env["PSEUDOLIFE_NATIVE_ARCHIVE_URL"] = shell.path(shell.tmp / "release")
    return env


def _whole(shell: _Shell, args: str) -> subprocess.CompletedProcess[str]:
    """The whole installer with ``args``, against a local fake release and a
    shim layout inside the disposable home."""
    with user_path_unchanged(shell.home):
        return shell.run(f"exec \"$BASH\" '{shell.path(INSTALL)}' {args}\n",
                         extra_env=installer_sandbox.layout(_release_env(shell), shell.tmp))


def _modes(shell: _Shell, *, extractor: str = "", model: str = "", url: str = "",
           after: str = "") -> subprocess.CompletedProcess[str]:
    return shell.run(
        f"EXTRACTOR='{extractor}'\nMODEL='{_q(model)}'\nEXTRACTOR_URL='{_q(url)}'\n"
        + _block("extractor modes") + after
        + "\nprintf 'EXTRACTOR=%s\\nMODEL=%s\\nURL=%s\\n' \"$EXTRACTOR\" \"$MODEL\" \"$EXTRACTOR_URL\"\n")


@pytest.mark.parametrize("old,new", sorted(ALIASES.items()))
@BASH
def test_an_old_mode_name_is_a_deprecated_alias_of_its_new_name(bash, tmp_path, old, new):
    proc = _modes(_Shell(bash, tmp_path), extractor=old)
    assert proc.returncode == 0, proc.stderr
    assert f"EXTRACTOR={new}\n" in proc.stdout
    [note] = [line for line in proc.stderr.splitlines() if "deprecated" in line]
    assert old in note and new in note


@pytest.mark.parametrize("mode", [m for m in MODES if not m.startswith("endpoint")])
@BASH
def test_every_new_mode_name_is_accepted(bash, tmp_path, mode):
    proc = _modes(_Shell(bash, tmp_path), extractor=mode)
    assert proc.returncode == 0, proc.stderr
    assert f"EXTRACTOR={mode}\n" in proc.stdout
    assert "deprecated" not in proc.stderr


@BASH
def test_an_unknown_mode_is_refused_with_the_new_names(bash, tmp_path):
    proc = _modes(_Shell(bash, tmp_path), extractor="sonnet")
    assert proc.returncode == 2
    for mode in MODES:
        assert mode in proc.stderr
    assert "sonnet-only" not in proc.stderr


NOTE = ("is not in this installer's known list; passing it to the shim unchanged "
        "(add it to the lists when it is a real release)")


@pytest.mark.parametrize("mode,model", [
    ("claude-only", "claude-opus-5"), ("claude-fallback", "claude-opus-5-5"),
    ("claude-only", "claude-fable-5"), ("openai-only", "gpt-6.1-terra"), ("claude-only", "claude-opus-5-6"),
    ("openai-fallback", "gpt-6-sol"), ("openai-only", "gpt-6-luna")])
@BASH
def test_a_listed_model_resolves_silently(bash, tmp_path, mode, model):
    proc = _modes(_Shell(bash, tmp_path), extractor=mode, model=model)
    assert proc.returncode == 0, proc.stderr
    assert f"MODEL={model}\n" in proc.stdout
    assert "known list" not in proc.stderr


@pytest.mark.parametrize("mode,model", [("claude-only", "claude-opus-6"),
                                        ("openai-fallback", "gpt-7-sol")])
@BASH
def test_an_unlisted_model_passes_through_to_the_shim_with_a_note(bash, tmp_path, mode, model):
    """A release is usable the day it ships: the lists are the menu, not a gate."""
    proc = _modes(_Shell(bash, tmp_path), extractor=mode, model=model)
    assert proc.returncode == 0, proc.stderr
    assert f"MODEL={model}\n" in proc.stdout
    [note] = [line for line in proc.stderr.splitlines() if "known list" in line]
    assert note == f"model {model} {NOTE}"


@pytest.mark.parametrize("model,successor", [("gpt-5.6-terra", "gpt-6.1-terra"), ("gpt-5.6-sol", "gpt-6.2-sol")])
@BASH
def test_a_retired_model_installs_its_successor_and_says_so(bash, tmp_path, model, successor):
    """Passed by flag or read back from ops/.env on a rerun: both reach this
    check. An endpoint's own model of the same name is not Codex's."""
    shell = _Shell(bash, tmp_path)
    proc = _modes(shell, extractor="openai-only", model=model)
    assert proc.returncode == 0, proc.stderr
    assert f"MODEL={successor}\n" in proc.stdout
    [note] = [line for line in proc.stderr.splitlines() if model in line]
    assert successor in note and "23 December 2026" in note and "known list" not in proc.stderr
    kept = _modes(shell, extractor="endpoint", model=model, url="http://pl.example.invalid:1/v1")
    assert f"MODEL={model}\n" in kept.stdout and "retirement" not in kept.stderr
    # A sidecar install that once recorded the id still repairs, without a word.
    sidecar = _modes(shell, extractor="sidecar", model=model)
    assert sidecar.returncode == 0 and sidecar.stderr == "", sidecar.stderr


@pytest.mark.parametrize("model", ["   ", "\t"])
@BASH
def test_a_blank_model_is_refused(bash, tmp_path, model):
    proc = _modes(_Shell(bash, tmp_path), extractor="claude-only", model=model)
    assert proc.returncode == 2
    assert "--model" in proc.stderr


@BASH
def test_an_empty_model_flag_is_refused(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _whole(shell, "--extractor claude-only --model '' --no-art")
    assert proc.returncode == 2
    assert "--model" in proc.stderr
    assert shell.logged() == []


@BASH
def test_the_sidecar_mode_takes_no_unlisted_model(bash, tmp_path):
    proc = _modes(_Shell(bash, tmp_path), extractor="sidecar", model="my-local-model")
    assert proc.returncode == 2
    assert "--model" in proc.stderr


@pytest.mark.parametrize("mode", ["endpoint", "endpoint-fallback"])
@BASH
def test_an_endpoint_mode_takes_any_model_name(bash, tmp_path, mode):
    proc = _modes(_Shell(bash, tmp_path), extractor=mode, model="org/qwen3.6-27b:q8_0",
                  url="http://pl.example.invalid:1234/v1/")
    assert proc.returncode == 0, proc.stderr
    assert "MODEL=org/qwen3.6-27b:q8_0\n" in proc.stdout
    assert "URL=http://pl.example.invalid:1234/v1\n" in proc.stdout


@pytest.mark.parametrize("model,url", [("", "http://pl.example.invalid:1234/v1"),
                                       ("my-model", "")])
@BASH
def test_an_endpoint_mode_needs_its_url_and_model(bash, tmp_path, model, url):
    proc = _modes(_Shell(bash, tmp_path), extractor="endpoint", model=model, url=url)
    assert proc.returncode == 2
    assert "--extractor-url" in proc.stderr and "--model" in proc.stderr


@BASH
def test_an_endpoint_url_must_be_http(bash, tmp_path):
    proc = _modes(_Shell(bash, tmp_path), extractor="endpoint", model="m",
                  url="pl.example.invalid:1234/v1")
    assert proc.returncode == 2
    assert "--extractor-url" in proc.stderr


@BASH
def test_an_extractor_url_needs_an_endpoint_mode(bash, tmp_path):
    proc = _modes(_Shell(bash, tmp_path), extractor="sidecar",
                  url="http://pl.example.invalid:1234/v1")
    assert proc.returncode == 2
    assert "--extractor-url" in proc.stderr


@pytest.mark.parametrize("mode,disabled", [
    ("sidecar", False), ("claude-only", True), ("claude-fallback", False),
    ("openai-only", True), ("openai-fallback", False), ("endpoint", True),
    ("endpoint-fallback", False)])
@BASH
def test_only_the_single_extractor_modes_disable_the_sidecar(bash, tmp_path, mode, disabled):
    proc = _modes(_Shell(bash, tmp_path), extractor=mode, model="m" if "endpoint" in mode else "",
                  url="http://pl.example.invalid:1234/v1" if "endpoint" in mode else "",
                  after="\nif extractor_disables_sidecar; then echo DISABLED=1; else echo DISABLED=0; fi\n")
    assert proc.returncode == 0, proc.stderr
    assert f"DISABLED={int(disabled)}" in proc.stdout


def _env_lines(shell: _Shell, mode: str, *, model: str = "", url: str = ""):
    return shell.run(
        f"EXTRACTOR='{mode}'\nMODEL='{_q(model)}'\nEXTRACTOR_URL='{_q(url)}'\nSHIM_PORT=8082\n"
        + _block("extractor env") + "\nextractor_env_lines\n")


@BASH
def test_endpoint_writes_the_named_server_and_model(bash, tmp_path):
    proc = _env_lines(_Shell(bash, tmp_path), "endpoint", model="org/qwen3.6-27b",
                      url="http://pl.example.invalid:1234/v1")
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout.splitlines() == [
        "PSEUDOLIFE_DREAM_BASE_URL=http://pl.example.invalid:1234/v1",
        "PSEUDOLIFE_DREAM_MODEL=org/qwen3.6-27b",
        "PSEUDOLIFE_DREAM_EXTRACTOR_MODE=primary"]


@BASH
def test_endpoint_fallback_keeps_the_sidecar_as_fallback(bash, tmp_path):
    proc = _env_lines(_Shell(bash, tmp_path), "endpoint-fallback", model="m",
                      url="https://pl.example.invalid/v1")
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout.splitlines() == [
        "PSEUDOLIFE_DREAM_BASE_URL=https://pl.example.invalid/v1",
        "PSEUDOLIFE_DREAM_MODEL=m",
        "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL=http://pseudolife-extractor:8081/v1",
        "PSEUDOLIFE_DREAM_FALLBACK_MODEL=extractor",
        "PSEUDOLIFE_DREAM_EXTRACTOR_MODE=auto"]


@pytest.mark.parametrize("url,written", [
    ("http://127.0.0.1:1234/v1", "http://host.docker.internal:1234/v1"),
    ("http://localhost:11434/v1", "http://host.docker.internal:11434/v1"),
    ("http://[::1]:1234/v1", "http://host.docker.internal:1234/v1")])
@BASH
def test_a_server_on_this_host_is_written_as_the_daemon_container_sees_it(
        bash, tmp_path, url, written):
    """The daemon runs in Docker, where this host is host.docker.internal
    (docker-compose.yml's extra_hosts), as the shim modes already write."""
    proc = _env_lines(_Shell(bash, tmp_path), "endpoint", model="m", url=url)
    assert proc.returncode == 0, proc.stderr
    assert f"PSEUDOLIFE_DREAM_BASE_URL={written}" in proc.stdout.splitlines()


@pytest.mark.parametrize("mode,port,dream_mode", [
    ("claude-only", "8082", "primary"), ("openai-fallback", "8086", "auto")])
@BASH
def test_the_shim_modes_still_write_the_shim_triple(bash, tmp_path, mode, port, dream_mode):
    shell = _Shell(bash, tmp_path)
    proc = shell.run(f"EXTRACTOR='{mode}'\nMODEL=''\nEXTRACTOR_URL=''\nSHIM_PORT={port}\n"
                     + _block("extractor env") + "\nextractor_env_lines\n")
    assert proc.returncode == 0, proc.stderr
    lines = proc.stdout.splitlines()
    assert f"PSEUDOLIFE_DREAM_BASE_URL=http://host.docker.internal:{port}/v1" in lines
    assert "PSEUDOLIFE_DREAM_MODEL=extractor" in lines
    assert f"PSEUDOLIFE_DREAM_EXTRACTOR_MODE={dream_mode}" in lines


def _host_rules() -> str:
    """The installer's reading of a URL's host, and its loopback rule without
    the native client's own answer, which has its own tests."""
    text = INSTALL.read_text(encoding="utf-8")
    start = text.index("daemon_url_host() {")
    return (text[start:text.index("\n}\n", start) + 3]
            + 'is_loopback_url() { case "$(daemon_url_host "$1")" in localhost|::1|127.*) return 0 ;; esac; return 1; }\n')


def _preflight(shell: _Shell, *, code: str = "200", curl_exit: int = 0,
               url: str = "http://pl.example.invalid:1234/v1"):
    _stub(shell.bin / "curl",
          "printf 'curl|%s\\n' \"$*\" >>\"$CALL_LOG\"\n"
          "printf '%s' \"$FAKE_CODE\"\nexit \"$FAKE_CURL_EXIT\"\n")
    return shell.run(f"EXTRACTOR=endpoint\nMODEL=m\nEXTRACTOR_URL='{_q(url)}'\n"
                     + _host_rules() + _block("endpoint preflight") + "\nendpoint_preflight\n",
                     extra_env={"FAKE_CODE": code, "FAKE_CURL_EXIT": str(curl_exit)})


@BASH
def test_endpoint_preflight_asks_the_models_route(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _preflight(shell)
    assert proc.returncode == 0, proc.stderr
    [call] = [line for line in shell.logged() if line.startswith("curl|")]
    assert "http://pl.example.invalid:1234/v1/models" in call
    assert "--max-time" in call


@pytest.mark.parametrize("url,direct", [
    ("http://127.0.0.1:1234/v1", True), ("http://localhost:11434/v1", True),
    ("http://host.docker.internal:1234/v1", True),
    ("http://10.0.0.6:8082/v1", False), ("http://host.docker.internal.example.com:1234/v1", False)])
@BASH
def test_endpoint_preflight_asks_a_server_on_this_computer_without_a_proxy(bash, tmp_path, url, direct):
    """As the daemon does (rust/daemon/src/http_client.rs)."""
    shell = _Shell(bash, tmp_path)
    proc = _preflight(shell, url=url)
    assert proc.returncode == 0, proc.stderr
    [call] = [line for line in shell.logged() if line.startswith("curl|")]
    assert f"{url}/models" in call
    assert ("--noproxy * " in call) is direct


@pytest.mark.parametrize("code,says", [("401", "PSEUDOLIFE_DREAM_API_KEY"),
                                       ("404", "/v1")])
@BASH
def test_endpoint_preflight_warns_but_continues_when_the_server_answers(
        bash, tmp_path, code, says):
    """Any HTTP answer means the server is reachable. A server that lists no
    models, or wants a key the installer never takes, is not refused."""
    proc = _preflight(_Shell(bash, tmp_path), code=code)
    assert proc.returncode == 0, proc.stderr
    assert "WARNING" in proc.stderr and says in proc.stderr


@BASH
def test_endpoint_preflight_refuses_an_unreachable_server(bash, tmp_path):
    proc = _preflight(_Shell(bash, tmp_path), code="000", curl_exit=7)
    assert proc.returncode == 1
    assert "http://pl.example.invalid:1234/v1/models" in proc.stderr


@BASH
def test_the_script_refuses_an_endpoint_mode_without_its_url(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _whole(shell, "--extractor endpoint --model m --no-art")
    assert proc.returncode == 2
    assert "--extractor-url" in proc.stderr
    assert shell.logged() == []


@BASH
def test_client_only_refuses_an_extractor_url(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    with user_path_unchanged(shell.home):
        proc = shell.run(f"exec '{shell.path(INSTALL)}' "
                         "--daemon-url http://100.64.0.2:8765 "
                         "--extractor-url http://pl.example.invalid:1234/v1 --no-art\n",
                         extra_env=_release_env(shell))
    assert proc.returncode == 2
    # The client-only refusal itself, not an unknown-flag usage exit.
    [line] = [line for line in proc.stderr.splitlines() if "client-only install" in line]
    assert "--extractor-url" in line
    assert shell.logged() == []


# -- one family rule for both shells --------------------------------------------

@pytest.mark.parametrize("mode,model,passes", [
    ("claude-only", "claude-opus-6", True), ("claude-fallback", "opus-6", False),
    ("claude-only", "gpt-7-sol", False), ("claude-only", "codex-7", False),
    ("claude-only", "gpt-5.6-terra", False),
    ("openai-only", "gpt-7-sol", True), ("openai-fallback", "codex-7", True),
    ("openai-only", "opus-6", False), ("openai-only", "claude-opus-6", False),
    ("openai-only", "claude-opus-5-5", False)])
@BASH
def test_a_model_id_must_belong_to_its_modes_family(bash, tmp_path, mode, model, passes):
    """claude-* modes take claude-* ids; openai-* modes take gpt-* or codex-*
    ids (the Codex shim honours both). Anything else is refused before the
    pass-through note, with the message install-native.ps1 gives."""
    proc = _modes(_Shell(bash, tmp_path), extractor=mode, model=model)
    if passes:
        assert proc.returncode == 0, proc.stderr
        assert f"model {model} {NOTE}" in proc.stderr
    else:
        assert proc.returncode == 2
        assert (f"--model '{model}' does not match extractor mode {mode}"
                in proc.stderr)
        assert "known list" not in proc.stderr


# -- free text is checked before it reaches ops/.env or a command line ----------

@pytest.mark.parametrize("mode,model", [
    ("claude-only", "claude opus"), ("claude-only", "claude-$HOME"),
    ("openai-only", 'gpt-"x"'), ("endpoint", "qwen #comment"), ("endpoint", "a;b")])
@BASH
def test_a_model_id_outside_the_safe_characters_is_refused(bash, tmp_path, mode, model):
    proc = _modes(_Shell(bash, tmp_path), extractor=mode, model=model,
                  url="http://pl.example.invalid:1234/v1" if mode == "endpoint" else "")
    assert proc.returncode == 2
    assert "letters, digits" in proc.stderr


@BASH
def test_an_endpoint_url_with_credentials_is_refused_and_not_echoed(bash, tmp_path):
    proc = _modes(_Shell(bash, tmp_path), extractor="endpoint", model="m",
                  url="http://user:hunter2@pl.example.invalid:1234/v1")
    assert proc.returncode == 2
    assert "credentials" in proc.stderr
    assert "hunter2" not in proc.stdout + proc.stderr


@pytest.mark.parametrize("url", ["http://pl.example.invalid:1234/v1 #x",
                                 'http://pl.example.invalid:1234/v1"',
                                 "http://pl.example.invalid:1234/$HOME"])
@BASH
def test_an_endpoint_url_outside_the_safe_characters_is_refused(bash, tmp_path, url):
    proc = _modes(_Shell(bash, tmp_path), extractor="endpoint", model="m", url=url)
    assert proc.returncode == 2
    assert "--extractor-url" in proc.stderr


# -- a server on this machine must be reachable from the daemon's container -----
# The probe asks from inside the daemon's container: with Python on the
# retired Python daemon (COMPOSE_ENGINE unset or python, as here), with curl
# on the Rust one (tests/test_installer_engine*.py).

def _probe(shell: _Shell, *, url: str, docker_exit: int = 0, uname: str = "Linux",
           mode: str = "endpoint"):
    _stub(shell.bin / "docker",
          "printf 'docker|%s\\n' \"$*\" >>\"$CALL_LOG\"\nexit \"$FAKE_DOCKER_EXIT\"\n")
    _stub(shell.bin / "uname", "printf '%s\\n' \"$FAKE_UNAME\"\n")
    return shell.run(
        f"EXTRACTOR='{mode}'\nMODEL=m\nEXTRACTOR_URL='{_q(url)}'\n"
        + _block("extractor env") + _block("endpoint container probe")
        + "\nendpoint_container_probe\nprintf 'STATE=%s\\n' \"$ENDPOINT_CONTAINER\"\n"
        + "describe_endpoint_container\n",
        extra_env={"FAKE_DOCKER_EXIT": str(docker_exit), "FAKE_UNAME": uname})


@BASH
def test_a_loopback_server_the_container_cannot_reach_is_flagged(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _probe(shell, url="http://127.0.0.1:11434/v1", docker_exit=1)
    assert proc.returncode == 0, proc.stderr
    # The probe's Python spans lines, so the logged call does too.
    log = shell.calls.read_text(encoding="utf-8")
    assert log.startswith("docker|exec pseudolife-mcp-daemon python")
    assert log.count("docker|") == 1
    assert "http://host.docker.internal:11434/v1" in log
    assert "STATE=unreachable" in proc.stdout
    for fix in ("OLLAMA_HOST", "llama-server --host", "Serve on Local Network"):
        assert fix in proc.stderr, fix
    assert re.search(r"\[!\] Extractor endpoint", proc.stdout)


@BASH
def test_a_loopback_server_the_container_reaches_passes(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _probe(shell, url="http://localhost:1234/v1", docker_exit=0, uname="Darwin")
    assert proc.returncode == 0, proc.stderr
    assert "STATE=reachable" in proc.stdout
    assert "WARNING" not in proc.stderr
    assert "bridge" not in proc.stdout + proc.stderr
    assert re.search(r"\[x\] Extractor endpoint", proc.stdout)


@BASH
def test_linux_always_says_what_the_rewrite_means(bash, tmp_path):
    proc = _probe(_Shell(bash, tmp_path), url="http://127.0.0.1:1234/v1", docker_exit=0)
    assert proc.returncode == 0, proc.stderr
    [note] = [line for line in proc.stdout.splitlines() if "bridge" in line]
    assert "127.0.0.1" in note


@pytest.mark.parametrize("mode,url", [("endpoint", "http://pl.example.invalid:1234/v1"),
                                      ("claude-only", "")])
@BASH
def test_nothing_is_probed_without_a_rewritten_loopback_url(bash, tmp_path, mode, url):
    shell = _Shell(bash, tmp_path)
    proc = _probe(shell, url=url, mode=mode)
    assert proc.returncode == 0, proc.stderr
    assert not [line for line in shell.logged() if line.startswith("docker|")]
    assert "Extractor endpoint" not in proc.stdout


# -- the CLI shim must be reachable from the daemon's container ------------------
# On Linux the shim autostart binds the docker bridge address, where a host
# firewall drops the container's traffic by default: the shim answered on
# the host, the install said Healthy and Done, and dreams paused for good
# (CachyOS with ufw enabled, 2026-10-25).

# A synthetic compose subnet (the tree guard admits 10.0.0.x).
SUBNET = "10.0.0.0/24"
UFW_RULE = ("sudo ufw allow from 10.0.0.0/24 to 172.17.0.1 port 8082 proto tcp "
            "comment 'pseudolife dream shim'")


def _ufw_files(shell: _Shell, *, enabled: str | None = "yes",
               policy: str | None = "DROP") -> str:
    """ufw.conf and /etc/default/ufw as the block reads them; None leaves
    a file missing."""
    conf, defaults = shell.tmp / "ufw.conf", shell.tmp / "ufw-defaults"
    if enabled is not None:
        conf.write_text(f"# ufw.conf\nENABLED={enabled}\nLOGLEVEL=low\n", encoding="utf-8")
    if policy is not None:
        defaults.write_text(f'IPV6=yes\nDEFAULT_INPUT_POLICY="{policy}"\n'
                            'DEFAULT_OUTPUT_POLICY="ACCEPT"\n', encoding="utf-8")
    return f"UFW_CONF='{shell.path(conf)}'\nUFW_DEFAULTS='{shell.path(defaults)}'\n"


def _shim_probe(shell: _Shell, *, mode: str = "claude-only", port: str = "8082",
                container: int = 1, host_up: bool = True, ufw: str = "drop",
                uname: str = "Linux", subnet: str = SUBNET, rule: str = "ask",
                sudo_exit: int = 0, ip_ok: bool = True,
                networks: dict[str, str] | None = None, finish: bool = False):
    """The probe block with stub docker, curl, ip, sudo and uname, under the
    installer's own `set -euo pipefail`. The container's request fails
    (``container``) until the stub sudo has added a rule."""
    _stub(shell.bin / "docker",
          "printf 'docker|%s\\n' \"$*\" >>\"$CALL_LOG\"\n"
          "case \"$1\" in\n"
          "  inspect) printf '%s \\n' \"$FAKE_NETWORKS\" ;;\n"
          # One network's IPAM subnets, as the -f template prints them.
          # docker network inspect -f <template> <name>: the name is $5.
          "  network) eval \"subnets=\\${FAKE_SUBNET_$5:-}\"; printf '%s \\n' \"$subnets\" ;;\n"
          "  exec) [ -e \"$CALL_LOG.ruled\" ] && exit 0; exit \"$FAKE_DOCKER_EXIT\" ;;\n"
          "esac\nexit 0\n")
    _stub(shell.bin / "sudo",
          "printf 'sudo|%s\\n' \"$*\" >>\"$CALL_LOG\"\n"
          "[ \"$FAKE_SUDO_EXIT\" = 0 ] || exit \"$FAKE_SUDO_EXIT\"\n"
          ": >\"$CALL_LOG.ruled\"\n")
    _stub(shell.bin / "uname", "printf '%s\\n' \"$FAKE_UNAME\"\n")
    _stub(shell.bin / "ip",
          "[ \"$FAKE_IP_OK\" = 1 ] || exit 1\n"
          "printf '    inet 172.17.0.1/16 scope global docker0\\n'\n")
    files = _ufw_files(shell, **{"drop": {}, "accept": {"policy": "ACCEPT"},
                                 "off": {"enabled": None, "policy": None}}[ufw])
    claude = "1" if mode.startswith("claude") else ""
    codex = "1" if mode.startswith("openai") else ""
    # Network name -> its IPAM subnets, space-separated (IPv6 included).
    networks = {"pseudolife-mcp_default": subnet} if networks is None else networks
    env = {f"FAKE_SUBNET_{name.replace('-', '_')}": value for name, value in networks.items()}
    env["FAKE_NETWORKS"] = " ".join(name.replace("-", "_") for name in networks)
    return shell.run(
        f"EXTRACTOR='{mode}'\nSHIM_PORT={port}\nFIREWALL_RULE={rule}\n"
        f"claude_shim_mode='{claude}'\ncodex_shim_mode='{codex}'\n"
        + _block("endpoint container probe") + files
        + "sleep() { :; }\n"
        + "shim_container_probe\nprintf 'STATE=%s\\n' \"$ENDPOINT_CONTAINER\"\n"
        + "describe_endpoint_container\n"
        + ("CLIENTS=''\n" + _block("client setup result") if finish else ""),
        strict="set -euo pipefail",
        extra_env={"FAKE_DOCKER_EXIT": str(container), "FAKE_UNAME": uname,
                   "FAKE_CURL_EXIT": "0" if host_up else "7",
                   "FAKE_HEALTH": '{"status": "ok"}',
                   "FAKE_SUDO_EXIT": str(sudo_exit), "FAKE_IP_OK": "1" if ip_ok else "0", **env})


def _calls(shell: _Shell, tool: str, sub: str = "") -> list[str]:
    return [line for line in shell.logged() if line.startswith(f"{tool}|{sub}")]


@BASH
def test_a_shim_the_container_reaches_passes(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, container=0)
    assert proc.returncode == 0, proc.stderr
    [call] = _calls(shell, "docker", "exec")
    assert call.startswith("docker|exec pseudolife-mcp-daemon python")
    assert "http://host.docker.internal:8082/v1" in shell.calls.read_text(encoding="utf-8")
    assert "STATE=reachable" in proc.stdout
    assert "WARNING" not in proc.stderr
    assert not _calls(shell, "sudo")
    assert re.search(r"\[x\] Extractor shim", proc.stdout)


@BASH
@pytest.mark.parametrize("state,fix", [
    ({"container": 0}, None), ({"rule": "yes"}, None),
    ({}, UFW_RULE), ({"rule": "no"}, UFW_RULE), ({"mode": "claude-fallback"}, UFW_RULE),
    ({"host_up": False}, "systemctl --user status pseudolife-sonnet-shim.service"),
    ({"ufw": "off"}, "172.17.0.1 port 8082/tcp in this host's firewall"),
    ({"subnet": "0.0.0.0/0"}, "172.17.0.1 port 8082/tcp in this host's firewall")])
def test_a_shim_behind_a_firewall_is_not_done(bash, tmp_path, state, fix):
    proc = _shim_probe(_Shell(bash, tmp_path), finish=True, **state)
    assert proc.returncode == (5 if fix else 0), proc.stdout + proc.stderr
    named = needs_you(proc.stdout)
    assert [fix in line for line in named] == ([True] if fix else []), named


@BASH
def test_ufw_names_the_rule_for_the_daemons_network_only(bash, tmp_path):
    """The rule names the daemon's own compose subnet, one address and one
    port: never Docker's whole pool, for hosts kept locked down on purpose."""
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell)
    assert proc.returncode == 0, proc.stderr
    # The autostart unit started moments ago: a few tries before warning.
    assert len(_calls(shell, "docker", "exec")) == 3
    assert "STATE=unreachable" in proc.stdout
    assert UFW_RULE in proc.stderr
    assert "/12" not in proc.stderr
    assert "dreams pause" in proc.stderr
    assert re.search(r"\[!\] Extractor shim", proc.stdout)


@BASH
def test_an_unattended_run_skips_the_rule_and_says_how_to_add_it(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, rule="ask")
    assert proc.returncode == 0, proc.stderr
    assert not _calls(shell, "sudo")
    assert "no terminal to ask on" in proc.stdout and "--firewall-rule yes" in proc.stdout


@BASH
def test_firewall_rule_no_never_runs_sudo(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, rule="no")
    assert proc.returncode == 0, proc.stderr
    assert not _calls(shell, "sudo")
    assert "Not added (--firewall-rule no)" in proc.stdout
    assert "STATE=unreachable" in proc.stdout


@BASH
def test_firewall_rule_yes_adds_the_rule_and_checks_it_worked(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, rule="yes")
    assert proc.returncode == 0, proc.stderr
    # No terminal here, so sudo must not ask for a password (-n): an
    # unattended run with --firewall-rule yes never waits on a prompt.
    [sudo] = _calls(shell, "sudo")
    assert sudo == ("sudo|-n ufw allow from 10.0.0.0/24 to 172.17.0.1 port 8082 proto tcp "
                    "comment pseudolife dream shim")
    # The probe after the rule is what says it happened.
    assert len(_calls(shell, "docker", "exec")) == 4
    assert "STATE=reachable" in proc.stdout
    assert "Added the ufw rule" in proc.stdout
    assert re.search(r"\[x\] Extractor shim", proc.stdout)


@BASH
def test_a_refused_sudo_leaves_the_command_to_run(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, rule="yes", sudo_exit=1)
    assert proc.returncode == 0, proc.stderr
    assert "STATE=unreachable" in proc.stdout
    assert "the ufw rule was not added" in proc.stderr
    assert UFW_RULE in proc.stderr


@BASH
def test_an_unreadable_subnet_never_falls_back_to_a_broad_rule(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, subnet="", rule="yes")
    assert proc.returncode == 0, proc.stderr
    assert not _calls(shell, "sudo")
    assert "docker network inspect pseudolife-mcp_default" in proc.stderr
    assert "from <subnet> to 172.17.0.1 port 8082" in proc.stderr


@pytest.mark.parametrize("networks", [
    {"pseudolife_mcp_default": "10.0.0.0/24", "proxy": "10.0.0.128/25"},
    {"pseudolife_mcp_default": "0.0.0.0/0"},
    {"pseudolife_mcp_default": "10.0.0.300/24"},
    {"pseudolife_mcp_default": "10.0.0.0/4"},
    {"pseudolife_mcp_default": "fd00:1::/64"}])
@BASH
def test_no_rule_is_offered_for_a_subnet_that_is_not_one_ipv4_network(bash, tmp_path, networks):
    """Several networks would be a guess, and 0.0.0.0/0, a bad octet or a
    /4 would open the port far wider than the daemon's network."""
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, rule="yes", networks=networks)
    assert proc.returncode == 0, proc.stderr
    assert not _calls(shell, "sudo")
    assert "from <subnet> to 172.17.0.1 port 8082" in proc.stderr
    assert not re.search(r"ufw allow from [0-9]", proc.stderr), proc.stderr


@BASH
def test_an_ipv6_subnet_beside_the_ipv4_one_is_ignored(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, rule="no",
                       networks={"pseudolife_mcp_default": "fd00:1::/64 10.0.0.0/24"})
    assert proc.returncode == 0, proc.stderr
    assert UFW_RULE in proc.stderr


@BASH
def test_an_invalid_firewall_rule_value_is_refused_before_anything_runs(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _whole(shell, "--firewall-rule maybe")
    assert proc.returncode == 2
    assert "invalid --firewall-rule 'maybe' (ask|yes|no)" in proc.stderr
    assert not _calls(shell, "docker")


@pytest.mark.parametrize("ufw", ["accept", "off"])
@BASH
def test_a_ufw_that_lets_the_traffic_through_is_not_blamed(bash, tmp_path, ufw):
    """Near miss: ufw enabled with an ACCEPT input policy, or not enabled,
    drops nothing, so the cause is another firewall and no rule is offered."""
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, mode="claude-fallback", ufw=ufw, rule="yes")
    assert proc.returncode == 0, proc.stderr
    assert "firewall" in proc.stderr and "172.17.0.1 port 8082/tcp" in proc.stderr
    assert "ufw" not in proc.stderr
    assert not _calls(shell, "sudo")
    assert "dreams fall back to the sidecar" in proc.stderr


@BASH
def test_a_shim_that_is_down_on_the_host_points_at_its_unit_not_the_firewall(bash, tmp_path):
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, mode="openai-only", port="8086", host_up=False, rule="yes")
    assert proc.returncode == 0, proc.stderr
    assert "Codex shim" in proc.stderr
    assert "systemctl --user status pseudolife-codex-shim.service" in proc.stderr
    assert "ufw" not in proc.stderr
    assert not _calls(shell, "sudo")


@BASH
def test_a_shim_answering_unhealthy_still_counts_as_answering(bash, tmp_path):
    """A shim whose CLI is signed out serves /health as 503; it still
    answers on the host, so the firewall is still the cause and the rule
    is still offered. `curl -f` once read the 503 as the shim being down."""
    shell = _Shell(bash, tmp_path)
    _stub(shell.bin / "curl",
          "printf 'curl|%s\\n' \"$*\" >>\"$CALL_LOG\"\n"
          "case \" $* \" in *\" -f\"*) exit 22 ;; esac\n"
          "printf '%s' '{\"status\": \"cli_error\"}'\n")
    proc = _shim_probe(shell, rule="no")
    assert proc.returncode == 0, proc.stderr
    assert "not answering" not in proc.stderr
    assert UFW_RULE in proc.stderr
    # The shim is on this computer, so no proxy answers for it.
    [call] = [line for line in shell.logged() if line.startswith("curl|")]
    assert "--noproxy * " in call and "http://172.17.0.1:8082/health" in call


@BASH
def test_a_host_without_docker0_falls_back_instead_of_aborting(bash, tmp_path):
    """`ip` failing (no docker0, no iproute2) under the installer's pipefail
    once aborted the install silently, before the warning and summary."""
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, ip_ok=False)
    assert proc.returncode == 0, proc.stderr
    assert UFW_RULE in proc.stderr
    assert re.search(r"\[!\] Extractor shim", proc.stdout)


@pytest.mark.parametrize("enabled,policy,drops", [
    ("yes", "DROP", True), ("yes", "REJECT", True), ("yes", None, True),
    ("yes", "ACCEPT", False), ("no", "DROP", False), (None, "DROP", False)])
@BASH
def test_ufw_drops_input_reads_the_switch_and_the_policy(bash, tmp_path, enabled, policy, drops):
    """Unprivileged: ufw.conf's ENABLED and /etc/default/ufw's input policy.
    A defaults file this user cannot read keeps ufw's default, DROP."""
    shell = _Shell(bash, tmp_path)
    proc = shell.run(_block("endpoint container probe")
                     + _ufw_files(shell, enabled=enabled, policy=policy)
                     + "if ufw_drops_input; then echo DROPS; else echo PASSES; fi\n",
                     strict="set -euo pipefail")
    assert proc.returncode == 0, proc.stderr
    assert ("DROPS" if drops else "PASSES") in proc.stdout


@pytest.mark.parametrize("mode,uname", [("sidecar", "Linux"), ("endpoint", "Linux"),
                                        ("claude-only", "Darwin")])
@BASH
def test_the_shim_probe_runs_only_for_a_shim_mode_on_linux(bash, tmp_path, mode, uname):
    """Docker Desktop routes host.docker.internal to this machine's loopback,
    where no bridge firewall stands between the container and the shim."""
    shell = _Shell(bash, tmp_path)
    proc = _shim_probe(shell, mode=mode, uname=uname, rule="yes")
    assert proc.returncode == 0, proc.stderr
    assert not _calls(shell, "docker")
    assert "Extractor shim" not in proc.stdout


def test_the_installer_probes_the_shim_once_the_daemon_is_healthy():
    text = INSTALL.read_text(encoding="utf-8")
    flow = text.split('step "Healthy: ', 1)[1]
    flow = flow.split("\nfi\n", 1)[0]
    assert "\n    endpoint_container_probe\n    shim_container_probe\n" in flow


def test_firewall_rule_is_a_documented_validated_flag():
    text = INSTALL.read_text(encoding="utf-8")
    usage = text.split("# >>> usage >>>", 1)[1].split("# <<< usage <<<", 1)[0]
    assert "--firewall-rule ask|yes|no" in usage
    assert '--firewall-rule) FIREWALL_RULE="$2"; shift 2 ;;' in text
    assert "invalid --firewall-rule '$FIREWALL_RULE' (ask|yes|no)" in text


# -- the compose override the installer owns ------------------------------------

def _markers() -> str:
    text = INSTALL.read_text(encoding="utf-8")
    return "\n".join(line for line in text.splitlines()
                     if re.match(r"^(LEGACY_(SHIM_)?)?OVERRIDE_MARKER=", line)) + "\n"


def _marker_texts() -> list[str]:
    return [line.split("=", 1)[1].strip('"') for line in _markers().splitlines()]


def _installer_state() -> str:
    """The recorded-choices block's installer_state, which the sidecar
    override writes its file through."""
    text = INSTALL.read_text(encoding="utf-8")
    [line] = [line for line in text.splitlines() if line.startswith("installer_state() {")]
    return line + "\n"


def _override(shell: _Shell, mode: str, first_line: str):
    override = shell.tmp / "docker-compose.override.yml"
    override.write_text(first_line + "\nservices:\n  mine: {}\n", encoding="utf-8")
    proc = shell.run(
        f"EXTRACTOR='{mode}'\nMODEL=''\nEXTRACTOR_URL=''\nCLIENT_ONLY=''\n"
        f"override_file='{shell.path(override)}'\n" + _markers() + _installer_state()
        + _block("extractor modes") + _block("sidecar override"))
    return proc, override


@pytest.mark.parametrize("marker", range(3))
@BASH
def test_every_installer_marker_is_owned(bash, tmp_path, marker):
    """A file headed by the current marker or either earlier one is the
    installer's: a sidecar mode removes it, a single-extractor mode rewrites
    it under the current marker. The rewrite is the native client's
    ``state write-file`` step, so this needs its build."""
    require_native_binary()
    texts = _marker_texts()
    assert len(texts) == 3
    proc, override = _override(_Shell(bash, tmp_path), "sidecar", texts[marker])
    assert proc.returncode == 0, proc.stderr
    assert not override.exists()
    again = tmp_path / "again"
    again.mkdir()
    proc, override = _override(_Shell(bash, again), "claude-only", texts[marker])
    assert proc.returncode == 0, proc.stderr
    lines = override.read_text(encoding="utf-8").splitlines()
    assert lines[0] == texts[0] and 'profiles: ["disabled"]' in lines[-1]


@pytest.mark.parametrize("mode", ["sidecar", "claude-only"])
@BASH
def test_an_operators_own_override_is_never_touched(bash, tmp_path, mode):
    proc, override = _override(_Shell(bash, tmp_path), mode, "# my own compose override")
    assert proc.returncode == 0, proc.stderr
    assert override.read_text(encoding="utf-8").startswith("# my own compose override\n")
    if mode == "claude-only":
        assert "not installer-managed" in proc.stdout


def test_the_new_flag_is_parsed_and_documented():
    sh = INSTALL.read_text(encoding="utf-8")
    assert '--extractor-url) EXTRACTOR_URL="$2"; shift 2 ;;' in sh
    usage = sh.split("# >>> usage >>>", 1)[1].split("# <<< usage <<<", 1)[0]
    assert "--extractor-url" in usage
    for old in ALIASES:
        assert old in usage  # named as a deprecated spelling
