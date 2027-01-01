"""A stand-in for ``pseudolife-mcp installer <step>`` in sliced installer tests.

    python tests/native_helper_standin.py <repo> <step> [args...]

The installers run their helpers as steps of the native client
(``native_helper`` in ``ops/install-native.sh``, ``Invoke-NativeHelper`` in
``ops/install-native.ps1``). A test that slices installer code has no staged
native client, so ``native_client_stub.HELPER_SH`` / ``HELPER_PS`` define those
functions to run this file, which answers each step:

- ``NATIVE_STEPS`` (the installer state, the bearer credentials, the daemon
  engine, Codex coordination, the Claude Desktop registration, the plugin
  marketplace, the Docker preflight and the volume names) with the real
  native client built from this checkout (``native_binary``). Their Python
  helpers are gone; without a build the step refuses, naming the build. One
  answer needs none: ``credentials gemini-guard`` in a home without a Gemini
  CLI settings file, which every fresh registration asks for.
- ``codex-hooks`` with the fixture repository's ``ops/setup-codex-hooks.py``,
  a fake that each test reaching this step writes there: the real helper
  was deleted with the Python package, and the native client's ``installer
  codex-hooks`` step replaced it.
- ``keep-volumes`` with one line and nothing else: the real step would start a
  container on the machine that runs the tests.
- ``backup-job`` with nothing but a line in ``FAKE_BACKUP_JOB_LOG`` when that
  is set: the real step would schedule a job on the machine that runs the tests.
- the rest (JSON field reads, the connect report, the loopback and pairing
  code rules, the hook settings) inline, as the installers' old inline
  readers answered them.

``rust/shim/tests/cli_installer_goldens.rs`` holds the native ``state``,
``credentials``, ``engine`` and ``volume-names`` steps to
``tests/fixtures/installer_native_goldens.json``.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# The steps the native client answers here: each replaced an ops/ Python
# helper that no longer exists.
NATIVE_STEPS = frozenset({
    "state", "credentials", "engine", "codex-credentials", "codex-runtime-defaults",
    "claude-desktop", "plugin-marketplace", "preflight-check", "volume-names",
})
# Steps answered by a script the test writes into its fixture repository.
SCRIPTS = {
    "codex-hooks": ("ops/setup-codex-hooks.py",),
}
# What a native step without a build exits with: neither a refusal (1) nor a
# usage error (2), which the installers read as answers.
NO_BINARY = 127


def native_binary() -> Path | None:
    """The native client the native steps run: ``PSEUDOLIFE_NATIVE_TEST_BINARY``
    when it names a file (as ``native_client_stub.real_binary`` reads it), else
    this checkout's debug build ``rust/target/debug/pseudolife-stdio[.exe]``,
    which is where CI builds the one it names. The sliced installers run this
    file under a fixture environment that does not carry the variable, so the
    build path is what reaches them."""
    value = os.environ.get("PSEUDOLIFE_NATIVE_TEST_BINARY", "")
    if value and Path(value).is_file():
        return Path(value)
    built = ROOT / "rust" / "target" / "debug" / ("pseudolife-stdio.exe" if os.name == "nt" else "pseudolife-stdio")
    return built if built.is_file() else None


def require_native_binary() -> Path:
    """The native client for a test that runs a native step, or a skip. With
    ``PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1`` (the CI lanes that build one)
    a missing build fails instead."""
    import pytest

    binary = native_binary()
    if binary is not None:
        return binary
    reason = ("the native client is not built: build pseudolife-stdio (cargo build -p pseudolife-stdio in rust/) "
              "or set PSEUDOLIFE_NATIVE_TEST_BINARY to it")
    if os.environ.get("PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED") == "1":
        pytest.fail(reason + " (PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1, so this is not skipped)")
    pytest.skip(reason)


def docker_with_the_daemon(directory: Path) -> dict[str, str]:
    """The environment of a Docker on this computer, whose container publishes
    the daemon at the default address and is still starting. The steps that
    hand an app this computer's token ask it for that address."""
    windows = os.name == "nt"
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "container.json").write_text(json.dumps([{
        "State": {"Running": True},
        "NetworkSettings": {"Ports": {"8765/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8765"}]}},
    }]) + "\n", encoding="utf-8")
    docker = directory / ("docker.cmd" if windows else "docker")
    docker.write_text(
        '@if "%~1"=="context" (echo npipe:////./pipe/docker_engine) else (type "%~dp0container.json")\n'
        if windows else
        '#!/bin/sh\n[ "$1" != context ] || { echo unix:///var/run/docker.sock; exit; }\n'
        'read -r told < "${0%/*}/container.json"; echo "$told"\n', encoding="utf-8")
    docker.chmod(0o755)
    return {"PSEUDOLIFE_DOCKER": str(docker)}


NOT_BUILT = "runs the native client, which is not built"


def skip_if_a_step_was_not_built(result):
    """After a run through the stand-in: a native step that found no build
    skips the test (or fails it under PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1)
    instead of letting it fail on what that step would have answered. A run
    that never reached such a step is left to its own assertions."""
    out, err = result.stdout or "", result.stderr or ""
    text = (out.decode(errors="replace") if isinstance(out, bytes) else out) + (
        err.decode(errors="replace") if isinstance(err, bytes) else err)
    if NOT_BUILT in text:
        require_native_binary()
    return result


def _report():
    try:
        return json.loads(sys.stdin.buffer.read().decode("utf-8-sig"))
    except ValueError:
        return None


def _connect_report(mode: str) -> int:
    report = _report()
    valid = isinstance(report, dict) and isinstance(report.get("rows"), list) and "exit" in report
    if mode == "valid":
        return 0 if valid else 1
    if not valid:
        return 0
    if mode == "error":
        print(report.get("error") or "")
        return 0
    rows = [row for row in report["rows"] if isinstance(row, dict)]
    if mode == "handled":
        print(" ".join(row["client"] for row in rows if row.get("place") == "registration"
                       and row.get("state") in ("current", "change")))
        return 0
    for row in rows:
        if row.get("state") == "absent" or (mode == "manual" and row.get("state") != "manual"):
            continue
        where = " ".join(part for part in (row.get("file") or "", "[%s]" % row["key"] if row.get("key") else "") if part)
        print("    %-8s %s %s%s" % (row.get("state"), row.get("client"), row.get("place"), ": " + where if where else ""))
        for key, change in (row.get("changes") or {}).items():
            old, new = (list(change) + [None, None])[:2]
            print("             %s: %s -> %s" % (key, "(unset)" if old is None else old, "(removed)" if new is None else new))
        if row.get("detail"):
            print("             " + row["detail"])
    return 0


def _codex_fields(kind: str) -> int:
    r = _report()
    try:
        if kind == "credentials":
            assert r["status"] in ("ready", "tokenless")
            assert isinstance(r.get("credential_file_configured"), bool)
            assert isinstance(r.get("connection_configured"), bool)
            print("1" if r["credential_file_configured"] else "0")
            print("1" if r["connection_configured"] else "0")
            print(r.get("credential_file_path") or "")
            print(r.get("daemon_url") or "")
        elif kind == "hooks":
            assert r["status"] in ("ready", "pending", "unavailable", "skipped")
            assert r["source"] in ("manual", "plugin", "skip")
            assert r["instructions"] in ("present", "appended", "skipped", "covered-by-hooks")
            for key in ("status", "source", "instructions", "recovery"):
                print(" ".join(str(r.get(key) or "").splitlines()))
            # The marketplace pin's optional fifth line (#2290).
            pin = r.get("marketplace")
            pin = pin if isinstance(pin, dict) else {}
            detail = pin.get("detail")
            if (
                pin.get("state") in ("pinned", "left", "failed")
                and isinstance(detail, str)
                and detail.strip()
            ):
                print(" ".join(detail.splitlines()))
        else:
            assert r["status"] == "ready"
            assert r["runtime_defaults"] in ("configured", "preserved")
            print(r["runtime_defaults"])
    except (AssertionError, KeyError, TypeError):
        return 1
    return 0


def _gemini_settings() -> Path:
    home = os.environ.get("GEMINI_CLI_HOME") or os.environ.get("USERPROFILE" if os.name == "nt" else "HOME", "")
    return Path(home) / ".gemini" / "settings.json"


def main(argv: list[str]) -> int:
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    repo, step, args = Path(argv[0]), argv[1], argv[2:]
    if step in NATIVE_STEPS or [step, *args] == ["hook-settings", "plugin-active"]:
        binary = native_binary()
        if binary is None and args[:1] == ["gemini-guard"] and not _gemini_settings().exists():
            print(json.dumps({"status": "not-verified", "entry": "none"}))
            return 0
        if binary is None:
            print(f"native helper stand-in: the installer step {step} runs the native client, which is not built: "
                  "build pseudolife-stdio (cargo build -p pseudolife-stdio in rust/) or set "
                  "PSEUDOLIFE_NATIVE_TEST_BINARY to it", file=sys.stderr)
            return NO_BINARY
        sys.stdout.flush()
        return subprocess.call([str(binary), "installer", step, *args])
    if step in SCRIPTS:
        script, *fixed = SCRIPTS[step]
        if step == "codex-hooks" and args[:1] == ["--checkout"]:
            args = args[2:]  # the Python helper reads the checkout it sits in
        return subprocess.call([sys.executable, str(repo / script), *fixed, *args])
    if step == "keep-volumes":
        print("Bank volumes: stand-in")
        return 0
    if step == "backup-job":
        log = os.environ.get("FAKE_BACKUP_JOB_LOG")
        if log:
            with open(log, "a", encoding="utf-8", newline="\n") as handle:
                handle.write(" ".join(args) + "\n")
        if args == ["ensure"]:
            print("Daily backup: stand-in")
        return int(os.environ.get("FAKE_BACKUP_JOB_EXIT", "0"))
    if step == "hook-settings":
        # The script's former heredocs, kept verbatim as the reference.
        reference = Path(__file__).resolve().parent / "install_hook_reference.py"
        return subprocess.call([sys.executable, str(reference), *args])
    if step == "json-field":
        report = _report()
        value = report.get(args[0]) if isinstance(report, dict) else None
        print(value if isinstance(value, str) else "")
        return 0
    if step == "json-string":
        value = _report()
        if not isinstance(value, str):
            return 1
        sys.stdout.buffer.write(value.encode("utf-8"))
        return 0
    if step == "connect-report":
        return _connect_report(args[0])
    if step == "codex-fields":
        return _codex_fields(args[0])
    # The frozen client's two rules, as copied in tests/client_credentials_fixture.py
    # (its checkout first on the path, ahead of a fixture repository's files).
    sys.path.insert(0, str(ROOT))
    if step == "is-loopback":
        from tests.client_credentials_fixture import _is_loopback_url
        return 10 if _is_loopback_url(args[0]) else 11
    if step == "pairing-code-valid":
        from tests.client_credentials_fixture import normalize_pairing_code
        line = sys.stdin.buffer.readline().decode("utf-8", "replace").rstrip("\r\n")
        return 10 if normalize_pairing_code(line) else 11
    print(f"native helper stand-in: unknown step {step}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
