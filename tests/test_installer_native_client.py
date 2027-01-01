"""The bash installer installs the native client from the release, never Python.

These run the installer's native-client block (``ops/install-native.sh``) and its
shim helpers in a throwaway home, against a fake release directory
(``PSEUDOLIFE_NATIVE_ARCHIVE_URL``) whose archive holds a stub
``pseudolife-mcp``. ``python``, ``python3``, ``py``, ``pip`` and ``pipx`` on
PATH are stubs that record any call, and every test asserts none was made.
With ``PSEUDOLIFE_NATIVE_TEST_BINARY`` set (a built native client from the
same commit), ``test_the_real_client_installs_and_answers_the_installer_steps``
runs the real one instead of the stub.
"""
from __future__ import annotations

import hashlib
import io
import os
from pathlib import Path
import shutil
import re
import struct
import subprocess
import sys
import tarfile
import zipfile

import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from tests.installer_protocol import LEVEL, PS_LEVEL, RUST_LEVEL

from tests import installer_sandbox
from tests import native_client_stub


ROOT = Path(__file__).resolve().parents[1]
VERSION = "9.8.7"
TARGET = "x86_64-unknown-linux-gnu"
ASSET = f"pseudolife-mcp-{VERSION}-{TARGET}.tar.gz"


def _bash() -> str | None:
    for candidate in (r"C:\Program Files\Git\bin\bash.exe" if os.name == "nt" else None, shutil.which("bash")):
        if candidate and Path(candidate).is_file():
            try:
                if subprocess.run([candidate, "-c", "exit 0"], capture_output=True, timeout=10).returncode == 0:
                    return candidate
            except (OSError, subprocess.TimeoutExpired):
                continue
    return None


BASH = _bash()
pytestmark = pytest.mark.skipif(BASH is None, reason="needs a working bash")


def _p(path: Path) -> str:
    """A path as bash sees it (MSYS form under Git Bash, where tar reads
    ``C:`` as a remote host)."""
    text = path.as_posix()
    if os.name == "nt" and len(text) > 1 and text[1] == ":":
        return "/" + text[0].lower() + text[2:]
    return text


def _between(start: str, end: str) -> str:
    text = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8")
    assert text.count(start) == 1, start
    return start + text.split(start, 1)[1].split(end, 1)[0] + end


# The stub client: what the installer asks of the real one, logged.
STUB = r'''#!/bin/sh
printf '%s\n' "$*" >>"$NATIVE_CALLS"
printf '%s\n' "$0" >>"$NATIVE_CALLS.from"
case "$1" in
    version) [ -z "$STUB_HANG_VERSION" ] || exec sleep 600; echo "pseudolife-mcp 9.8.7"; [ -z "$STUB_BROKEN" ] || { echo "GLIBC_2.35 not found" >&2; exit 1; } ;;
    runtime)
        if [ "$2" = install ] && [ "$3" = --check ]; then
            if [ -n "$STUB_TUNNEL_TEXT" ]; then
                printf '%s\n' "$STUB_TUNNEL_TEXT" >&2
                exit "${STUB_TUNNEL_EXIT:-3}"
            fi
            if [ -n "$STUB_REFUSE_TUNNEL" ]; then
                echo "runtime install refused: this machine runs the Python client and a tunnel is registered to start by itself through it, so the client was not moved" >&2
                exit 3
            fi
            exit 0
        fi
        if [ -n "$STUB_REFUSE_TUNNEL_LATE" ]; then
            printf '%s\n' "${STUB_LATE_TEXT:-runtime install refused: this machine stays on the Python client: a tunnel is registered to start by itself}" >&2
            exit 3
        fi
        if [ -z "$STUB_NO_LAUNCHER" ]; then
            mkdir -p "$(dirname "$PSEUDOLIFE_SHIM_LAUNCHER")"
            cp "$0" "$PSEUDOLIFE_SHIM_LAUNCHER"; chmod 755 "$PSEUDOLIFE_SHIM_LAUNCHER"
        fi
        echo "$PSEUDOLIFE_SHIM_LAUNCHER" ;;
    update) [ "$2" = --native-capability ] && echo "pseudolife-mcp native-update-v1" ;;
    installer)
        if [ "$2" = --capability ]; then
            [ -z "$STUB_HANG_CAPABILITY" ] || exec sleep 600
            if [ -n "$STUB_V0240" ]; then
                # What v0.24.0's client answers: a usage error, exit 2.
                printf '%s\n' "installer: expected an installer step: migrate-registrations, codex-credentials, codex-runtime-defaults, codex-hooks, claude-desktop" >&2
                exit 2
            fi
            printf '%s\n' "${STUB_CAPABILITY-pseudolife-mcp installer-protocol $STUB_LEVEL}"
        fi
        if [ "$2" = expose ] && [ -n "${STUB_EXPOSE:-}" ]; then printf '%s\n' "$STUB_EXPOSE"; fi
        # A flat JSON object's string field, as the real step reads it.
        if [ "$2" = json-field ]; then sed -n "s/.*\"$3\": \"\([^\"]*\)\".*/\1/p"; fi
        if [ "$2" = migrate-registrations ]; then
            case "$STUB_MOVES" in
                moved) echo "moved $4 to the native client at $PSEUDOLIFE_SHIM_LAUNCHER (each changed file has a private backup)" ;;
                current) echo "$4 already runs the native client; nothing changed" ;;
                *) echo "no registration moved; nothing changed ($4 still runs /opt/x: left as it is)" ;;
            esac
        fi ;;
esac
'''


REAL = native_client_stub.real_binary()


def _release(directory: Path, *, sums_override: str | None = None, extra_line: bool = False,
             omit: bool = False, real: bool = False) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    buffer = io.BytesIO()
    asset = ASSET
    if real:
        # The built client, packed as the release packs it for this host.
        target = native_client_stub.host_target()
        if target and target.endswith("windows-msvc"):
            asset = f"pseudolife-mcp-{VERSION}-{target}.zip"
            import zipfile
            with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
                archive.writestr("pseudolife-mcp.exe", REAL.read_bytes())
        else:
            asset = f"pseudolife-mcp-{VERSION}-{target}.tar.gz"
            with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
                info = tarfile.TarInfo("pseudolife-mcp")
                data = native_client_stub.release_copy(REAL, directory.parent / "packed").read_bytes()
                info.size = len(data)
                info.mode = 0o755
                archive.addfile(info, io.BytesIO(data))
    else:
        data = STUB.encode()
        with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
            info = tarfile.TarInfo("pseudolife-mcp")
            info.size = len(data)
            info.mode = 0o755
            archive.addfile(info, io.BytesIO(data))
    (directory / asset).write_bytes(buffer.getvalue())
    digest = hashlib.sha256(buffer.getvalue()).hexdigest()
    lines = [] if omit else [f"{sums_override or digest}  {asset}"]
    if extra_line:
        lines.append(f"{digest}  {asset}")
    lines.append(f"{'0' * 64}  pseudolife-compose-{VERSION}.tar.gz")
    (directory / "SHA256SUMS").write_text("\n".join(lines) + "\n", encoding="utf-8")


def _crate_text(version: str) -> str:
    """The checkout's native client crate, with near misses around its
    version: other tables' `version` keys before and after it, an inline
    table, a capitalised key and a comment after the table header."""
    return ('[lints]\nversion = "0.0.2"\n[package] # the native client\nname = "pseudolife-stdio"\n'
            f'Version = "0.0.3"\nrmcp = {{ version = "0.0.4" }}\nversion = "{version}"\n\n'
            '[dependencies]\nversion = "0.0.1"\n')


def _run(tmp_path: Path, body: str, *, env: dict[str, str] | None = None, release: bool = True, host_only: bool = False,
         version: str = VERSION, manifest: str | None = None, **release_kwargs) -> subprocess.CompletedProcess:
    """Use the same sandbox for either the installer or its host-only control.
    The checkout's release version is its native client crate's (``manifest``
    replaces that file's text; ``""`` removes it); pyproject.toml carries a
    decoy version the installer must not read."""
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    repo = tmp_path / "repo"
    repo.mkdir(exist_ok=True)
    crate = repo / "rust" / "shim" / "Cargo.toml"
    crate.parent.mkdir(parents=True, exist_ok=True)
    if manifest == "":
        crate.unlink(missing_ok=True)
    else:
        crate.write_text(manifest if manifest is not None else _crate_text(version), encoding="utf-8", newline="\n")
    (repo / "pyproject.toml").write_text('[project]\nname = "x"\nversion = "0.0.9"\n', encoding="utf-8")
    base = tmp_path / "release"
    if release:
        _release(base, **release_kwargs)
    forbidden = tmp_path / "bin"
    forbidden.mkdir(exist_ok=True)
    for name in ("python", "python3", "py", "pip", "pip3", "pipx"):
        stub = forbidden / name
        stub.write_text(f'#!/bin/sh\necho "{name} $*" >>"$FORBIDDEN_CALLS"\nexit 99\n', encoding="utf-8", newline="\n")
        stub.chmod(0o755)
    if not host_only:
        body = "\n".join([
            "set -euo pipefail",
            'step() { echo "==> $*"; }',
            f"repo='{_p(repo)}'",
            _between("# >>> native client >>>", "# <<< native client <<<"),
            f"native_target() {{ echo {native_client_stub.host_target() if release_kwargs.get('real') else TARGET}; }}",
            _between('SHIM_TRIED=""\nSHIM_OK=""', "\ncli_env_flag() {").removesuffix("\ncli_env_flag() {"),
            body,
        ])
    launcher = home / "share" / "pseudolife-mcp" / "bin" / (
        "pseudolife-mcp.exe" if release_kwargs.get("real") and os.name == "nt" else "pseudolife-mcp")
    run_env = {
        "PATH": f"{_p(forbidden)}:/usr/bin:/bin",
        "HOME": _p(home),
        # Set inside the throwaway home: a Windows client finding these unset
        # would ask the system for the real folders.
        "USERPROFILE": str(home), "LOCALAPPDATA": str(home / "Local"), "APPDATA": str(home / "Roaming"),
        "TMPDIR": _p((tmp_path / "tmp")),
        "NATIVE_CALLS": _p((tmp_path / "native-calls")),
        "STUB_LEVEL": str(LEVEL),
        "FORBIDDEN_CALLS": _p((tmp_path / "forbidden-calls")),
        "PSEUDOLIFE_NATIVE_ARCHIVE_URL": _p(base),
        "PSEUDOLIFE_SHIM_LAUNCHER": _p(launcher),
        # The real client takes both layout overrides or neither.
        "PSEUDOLIFE_SHIM_RUNTIMES": _p(home / "share" / "pseudolife-mcp" / "runtimes"),
        "SYSTEMROOT": os.environ.get("SYSTEMROOT", ""),
    }
    (tmp_path / "tmp").mkdir(exist_ok=True)
    run_env.update(env or {})
    script_file = tmp_path / "run.sh"
    script_file.write_text(body + "\n", encoding="utf-8", newline="\n")
    installer_sandbox.require(run_env, tmp_path)
    result = subprocess.run([BASH, _p(script_file)], capture_output=True, text=True, env=run_env, timeout=120)
    forbidden_log = tmp_path / "forbidden-calls"
    assert not forbidden_log.exists(), f"the installer ran Python tooling: {forbidden_log.read_text()}"
    return result


def _calls(tmp_path: Path) -> list[str]:
    log = tmp_path / "native-calls"
    return log.read_text().splitlines() if log.exists() else []


def test_fresh_install_verifies_the_archive_and_installs_it_natively(tmp_path):
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "OK=$SHIM_OK PATH=$SHIM_PATH"')
    assert result.returncode == 0, result.stderr
    launcher = tmp_path / "home/share/pseudolife-mcp/bin/pseudolife-mcp"
    assert f"OK=1 PATH={_p(launcher)}" in result.stdout
    assert f"Native client {VERSION} installed at" in result.stdout
    calls = _calls(tmp_path)
    assert calls[0] == "version"
    install = next(c for c in calls if c.startswith("runtime install --archive"))
    downloads = tmp_path / "home/.pseudolife-mcp/downloads" / VERSION
    assert install == (f"runtime install --archive {_p(downloads / ASSET)} "
                       f"--sha256sums {_p(downloads / 'SHA256SUMS')} --version {VERSION}")
    assert "installer expose --json" in calls


@pytest.mark.parametrize("manifest", ["", '[package]\nname = "pseudolife-stdio"\nversion.workspace = true\n'],
                         ids=["no-crate", "no-literal-version"])
def test_a_checkout_without_a_native_release_version_is_refused_naming_the_crate(tmp_path, manifest):
    result = _run(tmp_path, "native_stage", manifest=manifest)
    assert result.returncode == 2
    assert ("The native pseudolife-mcp client cannot be installed: this checkout's rust/shim/Cargo.toml "
            "names no version. Check out a release tag (git checkout v<version>) and rerun.") in result.stderr
    assert _calls(tmp_path) == []


@pytest.mark.parametrize("manifest", [
    f'﻿[package]\r\nname = "pseudolife-stdio"\r\nversion = "{VERSION}"\r\n',
    f"[package]\nversion = '{VERSION}' # cut\n",
], ids=["byte-order-mark-crlf", "literal-string"])
def test_every_one_line_string_version_is_read(tmp_path, manifest):
    result = _run(tmp_path, 'native_stage; echo "VERSION=$NATIVE_VERSION"', manifest=manifest)
    assert result.returncode == 0, result.stderr
    assert f"VERSION={VERSION}" in result.stdout


def test_rerun_on_a_native_host_says_nothing_changed(tmp_path):
    first = _run(tmp_path, "native_stage; ensure_shim")
    assert first.returncode == 0, first.stderr
    second = _run(tmp_path, "native_stage; ensure_shim")
    assert second.returncode == 0, second.stderr
    assert f"Native client {VERSION} already installed at" in second.stdout
    assert "nothing changed" in second.stdout


@pytest.mark.parametrize(("code", "output", "diagnostic"), [
    (-1073741515, "", "Windows could not start the downloaded client because a system library is missing "
     "(exit code -1073741515, 0xC0000135). Install the Microsoft Visual C++ Redistributable for x64 before rerunning "
     "with this archive. To install without the Redistributable, check out a release tag that bundles the Windows C "
     "runtime and rerun that tag's installer with its matching archive."),
    (1, "version probe failed\nmore detail", "the downloaded client does not run on this host "
     "(exit code 1, version probe failed). Check that nothing (an antivirus or an execution policy) blocks it, and rerun."
     ""),
    (53, "", "the downloaded client does not run on this host (exit code 53). "
     "Check that nothing (an antivirus or an execution policy) blocks it, and rerun."),
    (29, "direct probe failed", "the downloaded client does not run on this host (exit code 29, direct probe failed). "
     "Check that nothing (an antivirus or an execution policy) blocks it, and rerun."),
    (124, "", "the downloaded client did not answer version within 30 s. "
     "Rerun; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues."),
])
def test_windows_version_probe_reports_its_exit_and_keeps_only_the_download(tmp_path, code, output, diagnostic):
    control = tmp_path / "host-control"
    control.mkdir()
    probe_env = {"STUB_VERSION_CODE": str(code), "STUB_VERSION_OUTPUT": output}
    host = _run(control, ":", release=False, host_only=True, env=probe_env)
    assert host.returncode == 0, host.stdout + host.stderr
    assets = tmp_path / "release"
    assets.mkdir()
    name = f"pseudolife-mcp-{VERSION}-x86_64-pc-windows-msvc.zip"
    archive = assets / name
    with zipfile.ZipFile(archive, "w") as stream:
        stream.writestr("pseudolife-mcp.exe", "#!/bin/sh\nexit 53\n")
    (assets / "SHA256SUMS").write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {name}\n", encoding="utf-8")
    result = _run(tmp_path, '''
native_target() { echo x86_64-pc-windows-msvc; }
cygpath() { printf '%s\\n' "$2"; }
unzip() {
    # Some Linux test hosts have no unzip. The real checksum still covers the ZIP.
    [ "$1 $2 $4 $5" = '-q -o pseudolife-mcp.exe -d' ] || return 1
    printf '%s\\n' '#!/bin/sh' 'printf "%s\\n" "direct probe failed"' 'exit 29' >"$6/$4"
}
powershell.exe() {
    [ -f "$PSEUDOLIFE_NATIVE_PROBE_EXE" ] || return 1
    # Its own modules only, before anything can format an error.
    case "$*" in
        *'$ErrorActionPreference = "Stop"'*'$env:PSModulePath = $PSHOME + "\\Modules"'*'ProcessStartInfo'*) ;;
        *) printf '%s\\n' 'the probe searched every installed module' >&2; return 1 ;;
    esac
    case "$STUB_VERSION_CODE" in
        29) printf '%s\\n' 'Method invocation is not permitted in this language mode' >&2; return 1 ;;
        124) return 124 ;;
    esac
    printf '%s\\r\\n%s' "$STUB_VERSION_CODE" "$STUB_VERSION_OUTPUT"
}
native_stage
echo STAGED
''', release=False, env=probe_env)
    home = tmp_path / "home"
    downloads = home / ".pseudolife-mcp" / "downloads" / VERSION
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert result.stderr.strip() == (
        f"The native pseudolife-mcp client cannot be installed: {diagnostic} "
        f"Nothing else was changed: the download in {_p(downloads)} is kept for a rerun (delete it to free the space)."
    )
    host_home = control / "home"
    host_entries = {path.relative_to(host_home) for path in host_home.rglob("*")}
    installed_entries = {path.relative_to(home) for path in home.rglob("*")}
    assert installed_entries - host_entries == {
        path.relative_to(home)
        for path in (downloads / name, downloads / "SHA256SUMS", downloads, downloads.parent, downloads.parent.parent)
    }
    probe_temp = tmp_path / "tmp"
    control_temp = control / "tmp"
    assert {path.relative_to(probe_temp) for path in probe_temp.rglob("*")} <= {
        path.relative_to(control_temp) for path in control_temp.rglob("*")
    }


# -- Unpacking the Windows archive (issue #2305) -------------------------------
# Git for Windows stopped shipping unzip in 2.56.1(2), so Git Bash unpacks the
# release's .zip with Windows PowerShell. Each test below forces its branch
# itself, whatever this host's /usr/bin holds: OFF_PATH hides an unzip, and a
# PowerShell or taskkill on PATH, from the installer's `command -v`, and
# SYSTEMROOT points at a fake Windows folder whose PowerShell is the stand-in
# below.
WINDOWS_ZIP = f"pseudolife-mcp-{VERSION}-x86_64-pc-windows-msvc.zip"
OFF_PATH = r'''
command() {  # this host's unzip, and any PowerShell or taskkill on PATH, are not there
    case "$1 ${2:-}" in "-v unzip"|"-v powershell.exe"|"-v taskkill.exe") return 1 ;; esac
    builtin command "$@"
}
'''
WINDOWS_HOST = r'''
native_target() { echo x86_64-pc-windows-msvc; }
cygpath() { printf '%s\n' "$2"; }
'''
# Windows PowerShell under the fake SYSTEMROOT. It records each call. For
# Expand-Archive it hands out the unpacked stub client, failing as the real
# one does when Git Bash passes on PowerShell 7's PSModulePath (exit 0,
# nothing written); for anything else (the version bridge) it fails, so the
# installer probes the client directly.
POWERSHELL_STANDIN = r'''#!/bin/sh
printf '%s\n' "$*" >>"$POWERSHELL_CALLS"
case "$*" in
    *add-user-path.ps1*) echo changed; exit 0 ;;
    *Expand-Archive*) ;;
    *) exit 1 ;;
esac
[ -z "${PSModulePath+set}" ] || exit 0
case "${STUB_EXPAND:-}" in
    fail) echo "Expand-Archive : Access to the path is denied." >&2; exit 1 ;;
    empty) exit 0 ;;
esac
cp "$STUB_UNPACKED" "$PSEUDOLIFE_UNPACK_DIR/pseudolife-mcp.exe"
'''


def _windows_release(tmp_path: Path) -> dict[str, str]:
    """The release's Windows archive holding the stub client, a fake Windows
    folder whose PowerShell is the stand-in, and the environment naming both."""
    assets = tmp_path / "release"
    assets.mkdir()
    archive = assets / WINDOWS_ZIP
    with zipfile.ZipFile(archive, "w") as stream:
        stream.writestr("pseudolife-mcp.exe", STUB)
    (assets / "SHA256SUMS").write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {WINDOWS_ZIP}\n",
                                       encoding="utf-8")
    unpacked = tmp_path / "unpacked-client"
    unpacked.write_text(STUB, encoding="utf-8", newline="\n")
    unpacked.chmod(0o755)
    windows = tmp_path / "windows"
    powershell = windows / "System32" / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    powershell.parent.mkdir(parents=True)
    powershell.write_text(POWERSHELL_STANDIN, encoding="utf-8", newline="\n")
    powershell.chmod(0o755)
    return {"SYSTEMROOT": _p(windows), "STUB_UNPACKED": _p(unpacked),
            "POWERSHELL_CALLS": _p(tmp_path / "powershell-calls"),
            # What Git Bash passes on when PowerShell 7 started it.
            "PSModulePath": r"C:\Program Files\PowerShell\7\Modules"}


def _powershell_calls(tmp_path: Path) -> list[str]:
    log = tmp_path / "powershell-calls"
    return log.read_text().splitlines() if log.exists() else []


def _downloads(tmp_path: Path) -> str:
    return _p(tmp_path / "home" / ".pseudolife-mcp" / "downloads" / VERSION)


def test_without_unzip_windows_powershell_under_systemroot_unpacks_and_installs(tmp_path):
    # Forced: no unzip, no PowerShell on PATH, the stand-in under SYSTEMROOT.
    env = _windows_release(tmp_path)
    result = _run(tmp_path, WINDOWS_HOST + OFF_PATH + 'native_stage; ensure_shim; echo "OK=$SHIM_OK"',
                  release=False, env=env)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "OK=1" in result.stdout
    assert f"Native client {VERSION} installed at" in result.stdout
    unpacks = [call for call in _powershell_calls(tmp_path) if "Expand-Archive" in call]
    assert len(unpacks) == 1, _powershell_calls(tmp_path)
    # Windows PowerShell's own Archive module, by path; the paths come from
    # the environment, never spliced into the command.
    assert "Import-Module (Join-Path $PSHOME 'Modules\\Microsoft.PowerShell.Archive')" in unpacks[0]
    assert "$ErrorActionPreference = 'Stop'" in unpacks[0]
    # Only its own modules, so finding a command never reads every module
    # installed under Program Files (tens of seconds on a hosted runner).
    assert "$env:PSModulePath = $PSHOME + '\\Modules'; Import-Module" in unpacks[0]
    assert ("-LiteralPath $env:PSEUDOLIFE_UNPACK_ARCHIVE -DestinationPath $env:PSEUDOLIFE_UNPACK_DIR"
            in unpacks[0])
    assert str(tmp_path.name) not in unpacks[0]


def test_without_unzip_or_windows_powershell_the_refusal_names_the_cause_and_the_fix(tmp_path):
    # Forced: no unzip, no PowerShell on PATH, an empty Windows folder.
    env = _windows_release(tmp_path)
    empty = tmp_path / "empty-windows"
    empty.mkdir()
    env["SYSTEMROOT"] = _p(empty)
    result = _run(tmp_path, WINDOWS_HOST + OFF_PATH + "native_stage\necho STAGED", release=False, env=env)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert result.stderr.strip() == (
        f"The native pseudolife-mcp client cannot be installed: no program here unpacks {WINDOWS_ZIP}: unzip is "
        f"not on PATH, and Windows PowerShell is neither on PATH nor at "
        f"{_p(empty)}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe. Rerun with SYSTEMROOT naming the "
        f"Windows folder that holds System32\\WindowsPowerShell, or install from PowerShell 7 with "
        f"ops\\install.ps1, which unpacks the archive itself. Nothing else was changed: "
        f"the download in {_downloads(tmp_path)} is kept for a rerun (delete it to free the space)."
    )
    assert _powershell_calls(tmp_path) == []


def test_with_unzip_on_path_unzip_unpacks_and_powershell_does_not(tmp_path):
    # Forced: an unzip (a function, which `command -v` finds first).
    env = _windows_release(tmp_path)
    body = WINDOWS_HOST + r'''
unzip() {
    [ "$1 $2 $4 $5" = '-q -o pseudolife-mcp.exe -d' ] || return 1
    cp "$STUB_UNPACKED" "$6/$4"
    echo UNZIPPED
}
native_stage; ensure_shim; echo "OK=$SHIM_OK"
'''
    result = _run(tmp_path, body, release=False, env=env)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "UNZIPPED" in result.stdout and "OK=1" in result.stdout
    assert not [call for call in _powershell_calls(tmp_path) if "Expand-Archive" in call]


@pytest.mark.parametrize("behaviour, cause, fix", [
    ("fail", f"{WINDOWS_ZIP} could not be unpacked into a staging folder in {{tmp}} (Windows PowerShell's "
             "Expand-Archive exited 1; its message is above)",
     "Fix what that message names (often free space there, or an antivirus blocking the folder) and rerun."),
    ("empty", f"{WINDOWS_ZIP} unpacked without pseudolife-mcp.exe (Windows PowerShell's Expand-Archive reported "
              "success but left no such file)",
     "Rerun; if it persists, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues."),
])
def test_an_unpack_that_fails_or_leaves_no_client_names_the_unpacker(tmp_path, behaviour, cause, fix):
    env = _windows_release(tmp_path)
    env["STUB_EXPAND"] = behaviour
    result = _run(tmp_path, WINDOWS_HOST + OFF_PATH + "native_stage\necho STAGED", release=False, env=env)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert result.stderr.strip().splitlines()[-1] == (
        f"The native pseudolife-mcp client cannot be installed: {cause.format(tmp=_p(tmp_path / 'tmp'))}. {fix} "
        f"Nothing else was changed: the download in {_downloads(tmp_path)} is kept for a rerun "
        "(delete it to free the space)."
    )


def test_git_bash_puts_the_launcher_on_the_user_path_with_windows_powershell_under_systemroot(tmp_path):
    # Forced: no PowerShell on PATH, the stand-in under SYSTEMROOT (which
    # never touches the registry; the body stops unless it is the one found).
    env = _windows_release(tmp_path)
    shim = tmp_path / "home" / "Local" / "pseudolife-mcp" / "bin" / "pseudolife-mcp.exe"
    body = WINDOWS_HOST + OFF_PATH + f'''
uname() {{ echo MINGW64_NT-10.0-26100; }}
[ "$(native_windows_program "$NATIVE_WINDOWS_POWERSHELL")" = "$SYSTEMROOT/System32/$NATIVE_WINDOWS_POWERSHELL" ] || exit 3
unset PSEUDOLIFE_SHIM_LAUNCHER
SHIM_PATH='{_p(shim)}'
native_user_path
printf 'NOTE=%s\\n' "$NATIVE_PATH_NOTE"
'''
    result = _run(tmp_path, body, release=False, env=env)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "is now first on your user PATH" in result.stdout, result.stdout + result.stderr
    # The window that the installer was started from keeps its old PATH.
    assert f'NOTE= (in this window, run it as "{_p(shim)}")' in result.stdout, result.stdout
    calls = _powershell_calls(tmp_path)
    assert len(calls) == 1 and "add-user-path.ps1" in calls[0], calls


@pytest.mark.skipif(os.name != "nt", reason="runs the real Windows PowerShell")
def test_windows_powershell_unpacks_with_its_own_archive_module_whatever_psmodulepath_names(tmp_path):
    # Forced: no unzip and no PowerShell on PATH, so the real Windows
    # PowerShell under the real SYSTEMROOT unpacks, with PSModulePath naming
    # first a module that would take Expand-Archive over and write nothing,
    # as PowerShell 7's own Archive module does under Windows PowerShell 5.1.
    assets = tmp_path / "release"
    assets.mkdir()
    archive = assets / WINDOWS_ZIP
    with zipfile.ZipFile(archive, "w") as stream:
        stream.writestr("pseudolife-mcp.exe", STUB)
    (assets / "SHA256SUMS").write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {WINDOWS_ZIP}\n",
                                       encoding="utf-8")
    decoy = tmp_path / "modules" / "Microsoft.PowerShell.Archive"
    decoy.mkdir(parents=True)
    (decoy / "Microsoft.PowerShell.Archive.psm1").write_text(
        "function Expand-Archive { param([string]$LiteralPath, [string]$DestinationPath, [switch]$Force) }\n"
        "Export-ModuleMember -Function Expand-Archive\n", encoding="utf-8")
    # The staging folder's path holds an apostrophe, which ends a quoted
    # PowerShell string (a profile folder whose name holds one, under C:\Users\<user>).
    temp = tmp_path / "it's temp"
    temp.mkdir()
    body = 'native_target() { echo x86_64-pc-windows-msvc; }\n' + OFF_PATH + 'native_stage; ensure_shim; echo "OK=$SHIM_OK"'
    result = _run(tmp_path, body, release=False, env={"PSModulePath": str(tmp_path / "modules"), "TMPDIR": _p(temp)})
    assert result.returncode == 0, result.stdout + result.stderr
    assert "OK=1" in result.stdout
    assert f"Native client {VERSION} installed at" in result.stdout


@pytest.mark.skipif(os.name != "nt", reason="a Bash job's Windows process id (/proc/<pid>/winpid) exists only under Git Bash")
def test_a_hung_windows_probe_is_stopped_by_taskkill_under_systemroot(tmp_path):
    # Forced: no taskkill on PATH, a stand-in under the fake SYSTEMROOT. The
    # bounded command outlives a one-second deadline, so the installer stops
    # its Windows process tree before it gives up.
    windows = tmp_path / "windows"
    taskkill = windows / "System32" / "taskkill.exe"
    taskkill.parent.mkdir(parents=True)
    taskkill.write_text('#!/bin/sh\nprintf \'%s\\n\' "$*" >>"$TASKKILL_CALLS"\n', encoding="utf-8", newline="\n")
    taskkill.chmod(0o755)
    calls = tmp_path / "taskkill-calls"
    body = WINDOWS_HOST + OFF_PATH + 'NATIVE_PROBE_SECONDS=1\nrc=0; native_bounded windows sleep 600 || rc=$?\necho "RC=$rc"'
    result = _run(tmp_path, body, release=False, env={"SYSTEMROOT": _p(windows), "TASKKILL_CALLS": _p(calls)})
    assert result.returncode == 0, result.stdout + result.stderr
    assert "RC=124" in result.stdout
    assert calls.exists(), "taskkill under SYSTEMROOT was not started"
    [call] = calls.read_text().splitlines()
    assert re.fullmatch(r"//PID [0-9]+ //T //F", call), call


@pytest.mark.parametrize("case, expected", [
    ("mismatch", "does not match the release's SHA256SUMS"),
    ("duplicate", "lists " + ASSET + " 2 times, not once"),
    ("missing", f"publishes no native client for {TARGET} (its SHA256SUMS lists no {ASSET})"),
    ("no-release", "has no SHA256SUMS"),
])
def test_a_bad_or_missing_release_refuses_before_anything_changes(tmp_path, case, expected):
    kwargs = {"mismatch": {"sums_override": "f" * 64}, "duplicate": {"extra_line": True},
              "missing": {"omit": True}}.get(case, {})
    result = _run(tmp_path, "native_stage; echo STAGED", release=case != "no-release", **kwargs)
    assert result.returncode == 2
    assert expected in result.stderr
    # Nothing on the host; a download already verified is named as kept.
    assert re.search(r"Nothing (else )?was changed", result.stderr)
    assert "STAGED" not in result.stdout
    assert not (tmp_path / "home/share").exists()
    assert not any(c.startswith("runtime") for c in _calls(tmp_path))


def test_an_unsupported_platform_refuses_naming_the_supported_ones(tmp_path):
    result = _run(tmp_path, "native_target() { :; }; native_stage; echo STAGED")
    assert result.returncode == 2
    assert "no native client is published for this platform" in result.stderr
    assert "--client-only" in result.stderr
    assert "STAGED" not in result.stdout
    assert _calls(tmp_path) == []


def test_a_binary_that_cannot_run_here_refuses_before_install(tmp_path):
    result = _run(tmp_path, "native_stage; echo STAGED", env={"STUB_BROKEN": "1"})
    assert result.returncode == 2
    assert "does not run on this host" in result.stderr
    assert "glibc 2.35" in result.stderr
    assert _calls(tmp_path) == ["version"]


@pytest.mark.parametrize("answer", [
    {"STUB_V0240": "1"},                                              # v0.24.0: a usage error
    {"STUB_CAPABILITY": f"pseudolife-mcp installer-protocol {LEVEL - 1}"},  # an older protocol
    {"STUB_CAPABILITY": ""},                                          # says nothing
    {"STUB_CAPABILITY": "pseudolife-mcp installer-protocol one"},     # not the documented form
    {"STUB_CAPABILITY": f"pseudolife-mcp installer-protocol {LEVEL}\npseudolife-mcp installer-protocol 9"},  # two lines
    {"STUB_CAPABILITY": "pseudolife-mcp installer-protocol 99999999999999999999"},  # past any level
    {"STUB_CAPABILITY": f"pseudolife-mcp installer-protocol 0{LEVEL}"},  # a leading zero
    {"STUB_CAPABILITY": f"installer: pseudolife-mcp installer-protocol {LEVEL}"},
    {"STUB_CAPABILITY": f"pseudolife-mcp installer-protocol {LEVEL} "},  # trailing space
])
def test_a_release_older_than_this_installer_is_refused_before_anything_changes(tmp_path, answer):
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "REACHED"', env=answer)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "REACHED" not in result.stdout
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    # The true cause and the one fix: which release, from which checkout.
    assert f"the native client {VERSION} predates this installer" in line
    assert "installer --capability" in line and f"installer-protocol {LEVEL} or newer" in line
    # The one fix: the newest release's checkout, as a command that runs as
    # printed (test_the_newest_release_command_checks_out_the_newest_tag).
    assert f"Check out the newest release and rerun its installer: {NEWEST_RELEASE}" in line
    assert "PSEUDOLIFE_SHIM_ENGINE" not in line and "Python" not in line
    assert "release_assets" not in line and "PSEUDOLIFE_NATIVE_ARCHIVE_URL" not in line
    # What a refusal after the download leaves: the verified download only.
    assert "Nothing else was changed" in line and "kept for a rerun" in line
    assert ".pseudolife-mcp" in line and "downloads" in line
    calls = _calls(tmp_path)
    assert "installer --capability" in calls
    assert not any(call.startswith(("runtime", "installer expose", "installer migrate")) for call in calls)
    assert not (tmp_path / "home/share/pseudolife-mcp/bin/pseudolife-mcp").exists()


NEWEST_RELEASE = "git fetch --tags origin && git checkout \"$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)\""


def _git(*args, cwd):
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True, timeout=60,
                          env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"})


def test_the_newest_release_command_checks_out_the_newest_tag(tmp_path):
    # The command the refusals print, run as printed in a clone whose origin
    # carries tags that sort differently as text and as versions.
    origin = tmp_path / "origin"
    origin.mkdir()
    _git("init", "-q", "-b", "master", cwd=origin)
    commit = ("-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q")
    for tag in ("v0.9.0", "v0.10.0", "v0.10.1"):
        (origin / "f").write_text(tag, encoding="utf-8")
        _git("add", "f", cwd=origin)
        _git(*commit, "-m", tag, cwd=origin)
        _git("tag", tag, cwd=origin)
    (origin / "f").write_text("master", encoding="utf-8")
    _git(*commit, "-am", "ahead", cwd=origin)
    _git("tag", "not-a-release", cwd=origin)
    _git("clone", "-q", "--no-tags", str(origin), "clone", cwd=tmp_path)
    clone = tmp_path / "clone"
    result = subprocess.run([BASH, "-c", NEWEST_RELEASE], cwd=clone, capture_output=True, text=True, timeout=60,
                            env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"})
    assert result.returncode == 0, result.stderr
    assert (clone / "f").read_text(encoding="utf-8") == "v0.10.1"
    # The installer prints exactly this command.
    (tmp_path / "printed").mkdir()
    printed = _run(tmp_path / "printed", 'echo "$NATIVE_NEWEST_RELEASE"', release=False)
    assert printed.stdout.strip() == NEWEST_RELEASE


@pytest.mark.parametrize("level", [str(LEVEL), str(LEVEL + 1), "17"])
def test_a_release_with_this_installers_protocol_or_newer_installs(tmp_path, level):
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "OK=$SHIM_OK"',
                  env={"STUB_CAPABILITY": f"pseudolife-mcp installer-protocol {level}"})
    assert result.returncode == 0, result.stderr
    assert "OK=1" in result.stdout
    calls = _calls(tmp_path)
    assert calls.index("installer --capability") < calls.index("runtime install --check") < next(
        i for i, c in enumerate(calls) if c.startswith("runtime install --archive"))


@pytest.mark.parametrize("moves, status", [("moved", 0), ("current", 0), ("left", 1)])
def test_registration_move_succeeds_once_the_client_runs_the_launcher(tmp_path, moves, status):
    result = _run(tmp_path, 'native_stage; if shim_registration_migrates codex; then echo MOVED; else echo KEPT; fi',
                  env={"STUB_MOVES": moves})
    assert result.returncode == 0, result.stderr
    assert ("MOVED" if status == 0 else "KEPT") in result.stdout
    assert "installer migrate-registrations --client codex" in _calls(tmp_path)


def test_resolve_installed_shim_accepts_only_a_native_launcher(tmp_path):
    launcher = tmp_path / "home/share/pseudolife-mcp/bin/pseudolife-mcp"
    launcher.parent.mkdir(parents=True)
    launcher.write_text("#!/bin/sh\necho python launcher\n", encoding="utf-8", newline="\n")
    launcher.chmod(0o755)
    body = 'if resolve_installed_shim; then echo "FOUND $SHIM_PATH"; else echo NONE; fi'
    assert "NONE" in _run(tmp_path, body).stdout
    _run(tmp_path, "native_stage; ensure_shim")
    assert f"FOUND {_p(launcher)}" in _run(tmp_path, body).stdout


def test_the_installer_no_longer_installs_a_python_client():
    lines = (ROOT / "ops/install-native.sh").read_text(encoding="utf-8").splitlines()
    text = "\n".join(line for line in lines if not line.lstrip().startswith("#"))
    for gone in ("pipx install", "pip install --user", "ops/shim_runtime.py", "shim_runtime_python"):
        assert gone not in text, gone


def test_a_reported_launcher_that_does_not_exist_is_not_success(tmp_path):
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "OK=${SHIM_OK:-unset}"', env={"STUB_NO_LAUNCHER": "1"})
    assert result.returncode == 0, result.stderr
    assert "OK=unset" in result.stdout
    assert "the native client could not be installed" in result.stderr


def test_a_registered_tunnel_service_refuses_before_anything_changes(tmp_path):
    # The staged client's runtime install --check exits 3 when a tunnel
    # registered to start by itself runs this machine's Python client
    # (issue #1632): the preflight refuses, and nothing was changed.
    result = _run(tmp_path, "native_stage; echo STAGED", env={"STUB_REFUSE_TUNNEL": "1"})
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert "runtime install refused: this machine runs the Python client" in result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert (
        "cannot be installed: a tunnel is registered to start by itself through this machine's Python client, "
        "and the native client retired the tunnel command, so that registration would only fail. "
        "Remove the autostart with the command the line above names, then rerun the installer. "
        "That ends the tunnel for good, since the native client does not run tunnels; "
        "docs/guide/tunnels.md has the rest of the cleanup."
    ) in line
    assert "PSEUDOLIFE_SHIM_ENGINE" not in line
    assert ("cannot run " "a tunnel yet") not in result.stderr
    # The verified download is kept for the rerun; nothing else changed.
    assert "Nothing else was changed: the download in" in result.stderr
    assert not any(c.startswith("runtime install --archive") for c in _calls(tmp_path))
    assert not (tmp_path / "home" / "runtimes").exists()


# Every case the native client cannot serve refuses, with the cause and fix
# it had before and no Python route (maintainer rulings, 30 November and
# 1 December 2026: the Python client is retired), and changes nothing.
REFUSED_CAUSES = [
    ("platform", "native_target() { :; }; ", {}, {}, "no native client is published for this platform",
     "Run this installer on one of those (a machine there can use a daemon elsewhere with --client-only)."),
    ("no-archive", "", {}, {"omit": True}, f"release v{VERSION} publishes no native client for {TARGET}",
     "Run this installer on a platform the release carries."),
    ("does-not-run", "", {"STUB_BROKEN": "1"}, {}, "the downloaded client does not run on this host",
     "The Linux client needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12); run this installer on such a system."),
    ("old-release", "", {"STUB_V0240": "1"}, {}, f"the native client {VERSION} predates this installer",
     "Check out the newest release and rerun its installer: "),
    ("tunnel", "", {"STUB_REFUSE_TUNNEL": "1"}, {}, "a tunnel is registered to start by itself",
     "Remove the autostart with the command the line above names, then rerun the installer."),
]


@pytest.mark.parametrize("case, prefix, env, release, cause, fix", REFUSED_CAUSES, ids=[c[0] for c in REFUSED_CAUSES])
def test_a_machine_the_native_client_cannot_serve_is_refused_naming_no_python_route(tmp_path, case, prefix, env,
                                                                                    release, cause, fix):
    # The mark the Python-client wrapper once set, so a hand-back would show.
    result = _run(tmp_path, prefix + 'native_stage; ensure_shim; echo "STAGED"',
                  env={**env, "PSEUDOLIFE_INSTALLER_DEFAULTED": "1"}, **release)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert line.startswith(f"The native pseudolife-mcp client cannot be installed: {cause}"), line
    assert fix in line, line
    assert "Python client instead" not in line and "PSEUDOLIFE_SHIM_ENGINE" not in line, line
    assert re.search(r"Nothing (else )?was changed", line), line
    assert not any(c.startswith("runtime install --archive") for c in _calls(tmp_path))
    assert not (tmp_path / "home" / "share").exists()
    assert not _staging_folders(tmp_path), "the staged copy is removed"


def test_a_rerun_on_a_native_machine_it_cannot_serve_keeps_the_native_client(tmp_path):
    first = _run(tmp_path, "native_stage; ensure_shim")
    assert first.returncode == 0, first.stderr
    launcher = tmp_path / "home" / "share" / "pseudolife-mcp" / "bin" / "pseudolife-mcp"
    before = launcher.read_bytes()
    result = _run(tmp_path, 'native_stage; echo "STAGED"', env={"STUB_BROKEN": "1"})
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "does not run on this host" in line and "Python" not in line
    assert launcher.read_bytes() == before


def test_no_refusal_names_the_python_route(tmp_path):
    result = _run(tmp_path, 'native_stage', sums_override="f" * 64)
    assert result.returncode == 2
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "does not match the release's SHA256SUMS" in line
    assert "PSEUDOLIFE_SHIM_ENGINE" not in line and "Python" not in line, line


def test_an_unpublished_release_refuses_naming_the_newest_release(tmp_path):
    # The canonical release not published yet (a version cut before its
    # assets, issue #1994): a refusal naming the newest release's checkout.
    # A mirror the user named that lacks it is refused too.
    first = _fake_curl(tmp_path, 'printf 404\nexit 0\n')
    canonical = {"PSEUDOLIFE_NATIVE_ARCHIVE_URL": ""}
    result = _run(tmp_path, f"{first}; native_stage", release=False, env=canonical)
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "has no SHA256SUMS at https://github.com/" in line and "not published yet" in line
    assert f"Check out the newest published release and rerun its installer: {NEWEST_RELEASE} (if that" in line
    assert "Python" not in line and "PSEUDOLIFE_SHIM_ENGINE" not in line
    mirror = tmp_path / "mirror"
    mirror.mkdir()
    refused = _run(mirror, f"{_fake_curl(mirror, 'printf 404' + chr(10) + 'exit 0' + chr(10))}; native_stage",
                   release=False, env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": "https://mirror.example.invalid/v9.8.7"})
    assert refused.returncode == 2, refused.stdout + refused.stderr
    assert "has no SHA256SUMS" in refused.stderr


def test_installing_the_native_client_ends_a_recorded_python_choice(tmp_path):
    record = tmp_path / "home" / ".pseudolife-mcp" / "client-engine"
    record.parent.mkdir(parents=True)
    record.write_text("python\n", encoding="utf-8")
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "OK=$SHIM_OK"')
    assert result.returncode == 0, result.stderr
    assert "OK=1" in result.stdout
    assert not record.exists()
    [line] = [text for text in result.stdout.splitlines() if "The recorded Python client choice (" in text]
    assert "/.pseudolife-mcp/client-engine) is removed" in line, line
    if os.name != "nt":
        assert f"({_p(record)}) is removed" in line, line
    # A rerun says nothing more about it.
    again = _run(tmp_path, "native_stage; ensure_shim")
    assert "recorded Python client choice" not in again.stdout + again.stderr


LATE_TUNNEL = ("a tunnel is registered to start by itself through this machine's Python client, and the native "
               "client retired the tunnel command, so that registration would only fail")


def test_a_late_tunnel_refusal_before_any_change_stops_and_says_nothing_changed(tmp_path):
    # runtime install itself refuses after the preflight passed (its check
    # timed out, or the release has none), and nothing had changed yet.
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "GONE ON"', env={"STUB_REFUSE_TUNNEL_LATE": "1"})
    assert result.returncode == 2, result.stdout + result.stderr
    assert "GONE ON" not in result.stdout
    assert "runtime install refused: this machine stays on the Python client" in result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert line == (f"The native pseudolife-mcp client cannot be installed: {LATE_TUNNEL}. Remove the autostart "
                    "with the command the line above names, then rerun the installer. That ends the tunnel for good, "
                    "since the native client does not run tunnels; docs/guide/tunnels.md has "
                    "the rest of the cleanup. Nothing "
                    f"else was changed: the download in {_p(tmp_path / 'home' / '.pseudolife-mcp' / 'downloads' / VERSION)} "
                    "is kept for a rerun (delete it to free the space)."), line
    assert "keeps the Python client" not in result.stderr
    assert "stopped part way" not in result.stderr
    assert not (tmp_path / "home" / "share").exists()


def test_a_late_tunnel_refusal_after_a_change_stops_part_way_and_says_so(tmp_path):
    # An earlier step changed the host (ops/.env, a container): the stop says
    # the native client was not installed and that those steps are kept.
    result = _run(tmp_path, 'native_stage; NATIVE_HOST_CHANGING=1; trap native_exit EXIT; ensure_shim; echo "GONE ON"',
                  env={"STUB_REFUSE_TUNNEL_LATE": "1"})
    assert result.returncode == 1, result.stdout + result.stderr
    assert "GONE ON" not in result.stdout
    part = [text for text in result.stderr.splitlines() if "stopped part way" in text]
    assert part == [f"The install stopped part way: {LATE_TUNNEL}, so the native client was not installed. Remove the "
                    "autostart with the command the line above names (that ends the tunnel for good, since the native "
                    "client does not run tunnels). Then rerun the installer to finish; the "
                    "steps it already completed are kept."], result.stderr
    assert "cannot be installed" not in result.stderr, "no claim that nothing changed"
    assert "keeps the Python client" not in result.stderr
    assert not (tmp_path / "home" / "share").exists()


def test_one_run_installs_the_client_once(tmp_path):
    result = _run(tmp_path, "native_stage; ensure_shim; ensure_shim; shim_registration_migrates codex || true")
    assert result.returncode == 0, result.stderr
    assert sum(c.startswith("runtime install --archive") for c in _calls(tmp_path)) == 1


def test_an_archive_url_with_credentials_refuses_without_printing_them(tmp_path):
    result = _run(tmp_path, "native_stage; echo STAGED",
                  env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": "https://user:sekrit@mirror.example.com/v9"})
    assert result.returncode == 2
    assert "carries a user name or password" in result.stderr
    assert "sekrit" not in result.stdout + result.stderr
    assert "STAGED" not in result.stdout


def test_no_staged_copy_is_left_behind(tmp_path):
    result = _run(tmp_path, "native_stage; ensure_shim")
    assert result.returncode == 0, result.stderr
    assert not _staging_folders(tmp_path)
    assert (tmp_path / "home/.pseudolife-mcp/downloads" / VERSION / ASSET).is_file()


def _staging_folders(tmp_path: Path) -> list[Path]:
    return [*(tmp_path / "tmp").glob("pseudolife-native*"),
            *(tmp_path / "home/.pseudolife-mcp/downloads").glob("*/pseudolife-native*")]


# Issue #2734: a hardened system lets no program run from its temporary
# folder, or none from the home folders. Either one does for the installer.
@pytest.mark.skipif(os.name == "nt", reason="POSIX modes")
@pytest.mark.parametrize("noexec, used", [("tmp", "home"), ("home", "tmp"), ("neither", "tmp")])
def test_the_client_is_unpacked_where_a_program_may_run(tmp_path, noexec, used):
    forbid = f'chmod() {{ command chmod "$@"; case "$2" in "{_p(tmp_path / noexec)}"/*) [ -d "$2" ] || command chmod 600 "$2" ;; esac; }}\n'
    result = _run(tmp_path, forbid + "native_stage; ensure_shim")
    assert result.returncode == 0, result.stderr
    started = (tmp_path / "native-calls.from").read_text().splitlines()
    staged = [path for path in started if "/pseudolife-native." in path]
    assert staged and all(path.startswith(_p(tmp_path / used) + "/") for path in staged), started
    assert not _staging_folders(tmp_path)


GLIBC_FIX = "The Linux client needs glibc 2.35 or newer"
NOEXEC_FIX = "No program may run from "
RERUN_FIX = "Rerun; if it persists"


def _no_loader() -> str:
    """A program whose loader is missing, as an argument of bash's printf. On
    Linux it is an ELF file, as the client is: for a script with a missing
    interpreter bash exits 126 or 127, depending on its version."""
    if not sys.platform.startswith("linux"):
        return r"#!/no/such/loader\n"
    loader = b"/no/such/loader\0"
    with open(sys.executable, "rb") as program:
        header = bytearray(program.read(64))  # this machine's class, byte order and architecture
    struct.pack_into("=Q", header, 32, 64)  # e_phoff: the one program header follows
    struct.pack_into("=HH", header, 54, 56, 1)  # e_phentsize, e_phnum
    interp = struct.pack("=IIQQQQQQ", 3, 4, 120, 0, 0, len(loader), len(loader), 1)  # PT_INTERP
    return "".join(f"\\{byte:03o}" for byte in bytes(header) + interp + loader)


@pytest.mark.skipif(os.name == "nt", reason="POSIX modes")
@pytest.mark.parametrize("prefix, fix", [
    # Nothing at all may be made runnable there, as on a noexec mount.
    ('chmod() { command chmod "$@"; [ -d "$2" ] || command chmod 600 "$2"; }\n', NOEXEC_FIX),
    # Only the client may not run, a script beside it may: not the folder.
    ('chmod() { command chmod "$@"; case "$2" in */pseudolife-mcp) command chmod 600 "$2" ;; esac; }\n',
     RERUN_FIX),
    # It starts and fails for a reason of its own.
    ('native_bounded() { echo "something else broke"; return 1; }\n', RERUN_FIX),
    # The file is there and its loader is not: on Linux, a system without glibc.
    ('chmod() { command chmod "$@"; case "$2" in */pseudolife-mcp) '
     f'printf \'{_no_loader()}\' >"$2" ;; esac; }}\n', GLIBC_FIX if sys.platform.startswith("linux") else RERUN_FIX),
], ids=["noexec-folder", "client-only", "other-failure", "no-loader"])
def test_a_client_that_does_not_run_gets_the_fix_of_its_own_cause(tmp_path, prefix, fix):
    result = _run(tmp_path, prefix + "native_stage; echo STAGED")
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "does not run on this host" in line, line
    assert [text for text in (GLIBC_FIX, NOEXEC_FIX, RERUN_FIX) if text in line] == [fix], line
    assert not _staging_folders(tmp_path)


@pytest.mark.skipif(os.name == "nt", reason="POSIX modes")
def test_an_existing_state_directory_keeps_its_mode(tmp_path):
    state = tmp_path / "home" / ".pseudolife-mcp"
    state.mkdir(parents=True)
    state.chmod(0o755)
    result = _run(tmp_path, "native_stage; ensure_shim")
    assert result.returncode == 0, result.stderr
    assert (state.stat().st_mode & 0o777) == 0o755
    assert ((state / "downloads").stat().st_mode & 0o777) == 0o700


@pytest.mark.skipif(REAL is None, reason="set PSEUDOLIFE_NATIVE_TEST_BINARY to a built native client")
def test_the_real_client_installs_and_answers_the_installer_steps(tmp_path):
    # The installer's own steps run the staged client: the client's loopback
    # rule (10 = this machine) and a JSON field read, then the install.
    body = (
        "native_stage\n"
        "rc=0; native_helper is-loopback 'http://[::ffff:127.0.0.1]:8765' || rc=$?; echo \"LOOPBACK=$rc\"\n"
        "rc=0; native_helper is-loopback http://127.0.0.01:8765 || rc=$?; echo \"LEADING_ZERO=$rc\"\n"
        "echo \"FIELD=$(printf '%s' '{\"action\": \"start\"}' | native_helper json-field action)\"\n"
        "ensure_shim; echo \"OK=$SHIM_OK\"\n"
    )
    result = _run(tmp_path, body, real=True)
    assert result.returncode == 0, result.stderr + result.stdout
    assert "LOOPBACK=10" in result.stdout, result.stdout
    # As Python's ipaddress reads it: a leading zero is not this machine.
    assert "LEADING_ZERO=11" in result.stdout, result.stdout
    assert "FIELD=start" in result.stdout, result.stdout
    assert "OK=1" in result.stdout, result.stdout
    assert f"Native client {VERSION} installed at" in result.stdout


@pytest.mark.parametrize("report, shown", [
    ('{"state": "left", "detail": "user bin entry is already occupied; run the stable launcher by its full path"}',
     "pseudolife-mcp on PATH: user bin entry is already occupied; run the stable launcher by its full path"),
    ('{"state": "failed", "detail": "could not create the user bin link; run the stable launcher by its full path"}',
     "pseudolife-mcp on PATH: could not create the user bin link"),
    ('{"state": "linked", "detail": "linked user bin to the stable launcher", "hint": "/x is not on PATH: add it"}',
     "pseudolife-mcp on PATH: /x is not on PATH: add it"),
    ('{"state": "linked", "detail": "linked user bin to the stable launcher"}', None),
    ('{"state": "current", "detail": "user bin already reaches the stable launcher"}', None),
])
def test_the_launcher_exposure_is_said_unless_it_simply_worked(tmp_path, report, shown):
    # The installer steps of the stub client read JSON as the real one does.
    result = _run(tmp_path, "native_stage; ensure_shim", env={"STUB_EXPOSE": report})
    assert result.returncode == 0, result.stderr
    exposure = [line for line in result.stdout.splitlines() if "pseudolife-mcp on PATH" in line]
    if shown is None:
        assert exposure == [], result.stdout
    else:
        assert len(exposure) == 1 and shown in exposure[0], result.stdout


def test_the_installers_and_the_binary_name_one_protocol_level():
    # The level the installers require is the level this checkout's binary
    # answers: raising one without the others refuses every release.
    assert LEVEL == PS_LEVEL == RUST_LEVEL


def test_a_download_folder_that_cannot_be_made_is_named_not_the_network(tmp_path):
    home = tmp_path / "home"
    home.mkdir()
    (home / ".pseudolife-mcp").write_text("a file, not a folder\n", encoding="utf-8")
    result = _run(tmp_path, 'native_stage; echo STAGED')
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "/.pseudolife-mcp/downloads/" in line and "network" not in line
    assert line.endswith("Nothing was changed.")
    assert not any(call.startswith(("runtime", "version")) for call in _calls(tmp_path))


class _Status(BaseHTTPRequestHandler):
    """A release server that answers SHA256SUMS with one status."""
    status = 404

    def do_GET(self):
        self.send_response(self.status)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


def _serve(status: int) -> tuple[ThreadingHTTPServer, str]:
    handler = type("Handler", (_Status,), {"status": status})
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{server.server_address[1]}"


@pytest.mark.parametrize("status", [403, 500])
def test_a_sums_file_that_cannot_be_fetched_names_the_status_not_a_missing_file(tmp_path, status):
    server, url = _serve(status)
    try:
        result = _run(tmp_path, 'native_stage; echo STAGED', release=False, env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": url})
    finally:
        server.shutdown()
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert f"HTTP {status}" in line and "could not be fetched" in line and "retry" in line.lower()
    assert "has no SHA256SUMS" not in line


def test_a_sums_file_the_server_does_not_have_says_so(tmp_path):
    server, url = _serve(404)
    try:
        result = _run(tmp_path, 'native_stage; echo STAGED', release=False, env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": url})
    finally:
        server.shutdown()
    assert result.returncode == 2
    assert "has no SHA256SUMS" in result.stderr


@pytest.mark.parametrize("hang", ["STUB_HANG_VERSION", "STUB_HANG_CAPABILITY"])
def test_a_staged_client_that_does_not_answer_is_refused_in_time(tmp_path, hang):
    result = _run(tmp_path, 'native_stage; echo STAGED', env={hang: "1", "PSEUDOLIFE_NATIVE_PROBE_SECONDS": "2"})
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    step = "version" if hang == "STUB_HANG_VERSION" else "installer --capability"
    assert f"did not answer {step} within 2 s" in line


# -- round 4 ------------------------------------------------------------------

def _rewrite_sums(tmp_path: Path, separator: str) -> None:
    """The release's SHA256SUMS line for the archive, written with another separator."""
    _release(tmp_path / "release")
    digest = hashlib.sha256((tmp_path / "release" / ASSET).read_bytes()).hexdigest()
    (tmp_path / "release" / "SHA256SUMS").write_text(f"{digest}{separator}{ASSET}\n", encoding="utf-8")


def test_a_binary_mode_checksum_line_is_accepted(tmp_path):
    # `sha256sum` under Git Bash writes `<hash> *<name>` (binary mode): the
    # other standard form of a checksum line.
    _rewrite_sums(tmp_path, " *")
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "OK=$SHIM_OK"', release=False)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "OK=1" in result.stdout


@pytest.mark.parametrize("separator", [" ", "\t", "   ", " * "])
def test_a_checksum_line_in_no_standard_form_is_refused(tmp_path, separator):
    # The near miss: only two spaces or space-asterisk.
    _rewrite_sums(tmp_path, separator)
    result = _run(tmp_path, 'native_stage; echo STAGED', release=False)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert f"lists {ASSET} 0 times, not once" in result.stderr


def test_a_line_naming_the_archive_in_no_standard_form_is_not_a_missing_platform(tmp_path):
    # A listing for this platform that cannot be read is not a release
    # without this platform: its own cause, not that one.
    _rewrite_sums(tmp_path, " ")
    result = _run(tmp_path, 'native_stage; echo STAGED', release=False)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert f"lists {ASSET} 0 times, not once (a line names it in no standard checksum form)" in result.stderr
    assert "publishes no native client" not in result.stderr


def test_a_crlf_line_naming_the_archive_in_no_standard_form_refuses(tmp_path):
    # A SHA256SUMS saved with CRLF line ends (as Python's text mode writes
    # one on Windows) still names the archive.
    _release(tmp_path / "release")
    digest = hashlib.sha256((tmp_path / "release" / ASSET).read_bytes()).hexdigest()
    (tmp_path / "release" / "SHA256SUMS").write_bytes(f"{digest} {ASSET}\r\n".encode())
    result = _run(tmp_path, 'native_stage; echo STAGED', release=False)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert f"lists {ASSET} 0 times, not once (a line names it in no standard checksum form)" in result.stderr


@pytest.mark.parametrize("value, used", [
    ("08", "8"), ("09", "9"), ("010", "10"), ("7", "7"), ("00", "30"), ("0", "30"),
    ("", "30"), ("abc", "30"), ("1.5", "30"), ("-3", "30"), ("123456", "30"),
])
def test_the_probe_deadline_is_read_as_a_decimal_number_of_seconds(tmp_path, value, used):
    result = _run(tmp_path, 'echo "SECONDS=$NATIVE_PROBE_SECONDS"', env={"PSEUDOLIFE_NATIVE_PROBE_SECONDS": value})
    assert result.returncode == 0, result.stdout + result.stderr
    assert f"SECONDS={used}" in result.stdout
    # A value that cannot be used is named, with the deadline used instead.
    named = [line for line in result.stderr.splitlines() if "PSEUDOLIFE_NATIVE_PROBE_SECONDS" in line]
    if value and used == "30" and value not in ("30",):
        assert named and f"'{value}'" in named[0] and "30 s" in named[0], result.stderr
    else:
        assert not named, result.stderr


def test_a_leading_zero_deadline_still_refuses_with_the_timeout_cause(tmp_path):
    result = _run(tmp_path, 'native_stage; echo STAGED', env={"STUB_HANG_VERSION": "1", "PSEUDOLIFE_NATIVE_PROBE_SECONDS": "02"})
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "did not answer version within 2 s" in line and "does not run on this host" not in line


def _fake_curl(tmp_path: Path, script: str) -> str:
    """A curl stub, and the script line that puts it first on PATH. It is set
    inside the script, since a Git Bash login puts its own directories
    (/ucrt64/bin, /usr/bin) before a PATH it is given."""
    stubs = tmp_path / "curl-stub"
    stubs.mkdir()
    curl = stubs / "curl"
    curl.write_text("#!/bin/sh\n" + script, encoding="utf-8", newline="\n")
    curl.chmod(0o755)
    return f'PATH="{_p(stubs)}:$PATH"; hash -r'


def test_a_download_that_cannot_be_written_names_the_write_not_an_http_status(tmp_path):
    # curl's own exit 23 is a write error (a full disk): -w still printed 200.
    first = _fake_curl(tmp_path, "printf 200\nexit 23\n")
    result = _run(tmp_path, f"{first}; native_stage; echo STAGED", release=False,
                  env={"PSEUDOLIFE_NATIVE_ARCHIVE_URL": "https://release.example.invalid/v9.8.7"})
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "HTTP 200" not in line and "proxy" not in line
    assert "could not be written" in line and "curl exit 23" in line and ".pseudolife-mcp" in line


@pytest.mark.skipif(os.name == "nt", reason="builds a PATH without curl from /usr/bin")
def test_a_missing_downloader_is_named_not_the_network(tmp_path):
    tools = tmp_path / "no-curl"
    tools.mkdir()
    for directory in ("/usr/bin", "/bin"):
        for name in os.listdir(directory):
            if name in ("curl", "wget") or (tools / name).exists():
                continue
            try:
                (tools / name).symlink_to(Path(directory) / name)
            except OSError:
                pass
    result = _run(tmp_path, 'native_stage; echo STAGED', release=False,
                  env={"PATH": f"{_p(tmp_path / 'bin')}:{tools}",
                       "PSEUDOLIFE_NATIVE_ARCHIVE_URL": "https://release.example.invalid/v9.8.7"})
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "curl" in line and "network" not in line and "proxy" not in line
    assert "install curl" in line.lower()


def test_a_mismatched_archive_refusal_names_only_what_is_kept(tmp_path):
    result = _run(tmp_path, "native_stage; echo STAGED", sums_override="f" * 64)
    assert result.returncode == 2
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "was removed" in line
    # The archive is gone; only SHA256SUMS stays, and the refusal says so.
    assert "the download in" not in line
    assert "SHA256SUMS in" in line and "kept for a rerun" in line


# The archive name is matched literally: a version may carry regex
# metacharacters (a PEP 440 local version, `9.8.7+meta`), and `+` read as a
# quantifier both refused the real line and let another name's line apply.
LOCAL = "9.8.7+meta"


def _local_release(tmp_path: Path, named: str) -> None:
    """A release for LOCAL whose SHA256SUMS lists the archive's digest under ``named``."""
    _release(tmp_path / "release")
    data = (tmp_path / "release" / ASSET).read_bytes()
    (tmp_path / "release" / ASSET).unlink()
    real = f"pseudolife-mcp-{LOCAL}-{TARGET}.tar.gz"
    (tmp_path / "release" / real).write_bytes(data)
    (tmp_path / "release" / "SHA256SUMS").write_text(f"{hashlib.sha256(data).hexdigest()}  {named}\n", encoding="utf-8")


def test_a_version_with_a_plus_sign_matches_its_own_line(tmp_path):
    _local_release(tmp_path, f"pseudolife-mcp-{LOCAL}-{TARGET}.tar.gz")
    result = _run(tmp_path, 'native_stage; echo STAGED', release=False, version=LOCAL)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "STAGED" in result.stdout


def test_another_names_line_never_supplies_the_digest(tmp_path):
    # `9[.]8[.]7+meta` as a regex matches `9.8.77meta`: that line must not count.
    _local_release(tmp_path, f"pseudolife-mcp-9.8.77meta-{TARGET}.tar.gz")
    result = _run(tmp_path, 'native_stage; echo STAGED', release=False, version=LOCAL)
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert f"its SHA256SUMS lists no pseudolife-mcp-{LOCAL}-{TARGET}.tar.gz" in result.stderr


@pytest.mark.skipif(os.name == "nt", reason="an unreadable file needs POSIX permissions")
def test_a_local_release_file_that_cannot_be_copied_names_the_copy_not_curl(tmp_path):
    _release(tmp_path / "release")
    (tmp_path / "release" / "SHA256SUMS").chmod(0)
    try:
        result = _run(tmp_path, "native_stage; echo STAGED", release=False)
    finally:
        (tmp_path / "release" / "SHA256SUMS").chmod(0o644)
    assert result.returncode == 2, result.stdout + result.stderr
    [line] = [text for text in result.stderr.splitlines() if "cannot be installed" in text]
    assert "curl" not in line
    assert "could not be copied" in line and "release" in line


# -- the real client packed as a release ships it (native_client_stub.release_copy)


def _built_copy(tmp_path: Path) -> Path:
    """A stand-in for the built client (this interpreter's executable)."""
    import sys
    built = tmp_path / "built" / Path(sys.executable).name
    built.parent.mkdir()
    shutil.copyfile(sys.executable, built)
    return built


def test_the_packed_client_is_checked_against_the_release_binary_limit(tmp_path, monkeypatch):
    monkeypatch.setattr(native_client_stub, "archive_binary_limit", lambda: 10)
    built = _built_copy(tmp_path)
    before = hashlib.sha256(built.read_bytes()).hexdigest()
    with pytest.raises(AssertionError, match=r"bytes \(built: \d+ bytes\), past runtime install's 10-byte limit"):
        native_client_stub.release_copy(built, tmp_path / "packed")
    assert hashlib.sha256(built.read_bytes()).hexdigest() == before, "the built binary is never touched"


def test_the_release_binary_limit_is_read_from_the_rust_source():
    limit = native_client_stub.archive_binary_limit()
    assert isinstance(limit, int) and limit > 0


@pytest.mark.parametrize("required, outcome", [("1", "failed"), ("", "skipped")])
def test_a_missing_strip_fails_a_required_real_client_and_skips_otherwise(tmp_path, monkeypatch, required, outcome):
    import sys
    if not sys.platform.startswith("linux"):
        pytest.skip("only a Linux debug build embeds its debug info, so only Linux strips the packed copy")
    monkeypatch.setattr(shutil, "which", lambda name, *args, **kwargs: None)
    monkeypatch.setenv("PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED", required)
    # Both outcomes are caught, so a skip where a failure is due is a failure here.
    with pytest.raises((pytest.fail.Exception, pytest.skip.Exception), match="strip") as raised:
        native_client_stub.release_copy(_built_copy(tmp_path), tmp_path / "packed")
    assert raised.type is (pytest.fail.Exception if outcome == "failed" else pytest.skip.Exception)


def test_on_linux_the_packed_copy_is_stripped_and_the_built_binary_is_not(tmp_path, monkeypatch):
    import subprocess as subprocesses
    import sys
    if not sys.platform.startswith("linux") or shutil.which("strip") is None:
        pytest.skip("only Linux strips the packed copy, with binutils' strip")
    calls = []
    real_run = subprocesses.run

    def run(argv, *args, **kwargs):
        calls.append(list(argv))
        return real_run(argv, *args, **kwargs)
    monkeypatch.setattr(subprocesses, "run", run)
    built = _built_copy(tmp_path)
    before = hashlib.sha256(built.read_bytes()).hexdigest()
    packed = native_client_stub.release_copy(built, tmp_path / "packed")
    assert calls == [[shutil.which("strip"), "--strip-debug", str(packed)]]
    assert packed.parent == tmp_path / "packed" and packed != built
    assert hashlib.sha256(built.read_bytes()).hexdigest() == before


@pytest.mark.skipif(REAL is None, reason="set PSEUDOLIFE_NATIVE_TEST_BINARY to a built native client")
def test_the_packed_real_client_fits_the_release_limit(tmp_path):
    import sys
    packed = native_client_stub.release_copy(REAL, tmp_path / "packed")
    assert packed.stat().st_size <= native_client_stub.archive_binary_limit()
    if sys.platform.startswith("linux") and REAL.stat().st_size > native_client_stub.archive_binary_limit():
        # The hosted lane's debug build: only stripping makes it fit.
        assert packed.stat().st_size < REAL.stat().st_size


# What the published 0.27.0 client's runtime install --check prints (its
# tunnel_guard wording, before this installer stopped offering the Python
# client): a refusal, and a made-by-hand note on a run that goes on.
V0270_REFUSAL = (
    "runtime install refused: this machine stays on the Python client: a tunnel is registered to start by itself. "
    "Nothing was changed; to stay on it, rerun the installer with PSEUDOLIFE_SHIM_ENGINE=python in front of it, in "
    "place of any PSEUDOLIFE_SHIM_ENGINE=native. The native client has no tunnel service command to manage that "
    "registration after the move. To move to the native client, first remove the autostart with the service manager: "
    "systemctl --user disable --now pseudolife-tunnel-dot.service && rm /home/u/.config/systemd/user/"
    "pseudolife-tunnel-dot.service && systemctl --user daemon-reload && rm /home/u/.pseudolife-mcp/tunnel/"
    "pseudolife-tunnel-dot.service-owner (or, while this machine runs the Python client, with pseudolife-mcp tunnel "
    "service remove --profile dot), then rerun the installer. Registered: systemd user unit /home/u/.config/systemd/"
    "user/pseudolife-tunnel-dot.service. Removing autostart means the tunnel will no longer start on its own.")
V0270_REFUSAL_WINDOWS = V0270_REFUSAL.replace(
    "with PSEUDOLIFE_SHIM_ENGINE=python in front of it, in place of any PSEUDOLIFE_SHIM_ENGINE=native.",
    "after $env:PSEUDOLIFE_SHIM_ENGINE='python' in PowerShell, without setting it to native again.")
V0270_NOTE = (
    "warning: systemd user unit /home/u/.config/systemd/user/my-tunnel.service looks like a tunnel service made by "
    "hand. It starts this machine's launcher with tunnel run. Disable it with: systemctl --user disable --now "
    "my-tunnel.service ; /home/u/.config/systemd/user/my-tunnel.service can then be deleted. (or keep the Python "
    "client: rerun the installer with PSEUDOLIFE_SHIM_ENGINE=python in front of it, in place of any "
    "PSEUDOLIFE_SHIM_ENGINE=native)")


@pytest.mark.parametrize("text", [V0270_REFUSAL, V0270_REFUSAL_WINDOWS], ids=["unix", "windows"])
def test_a_v0270_tunnel_refusal_is_relayed_without_its_python_route(tmp_path, text):
    result = _run(tmp_path, "native_stage; echo STAGED", env={"STUB_TUNNEL_TEXT": text})
    assert result.returncode == 2, result.stdout + result.stderr
    assert "STAGED" not in result.stdout
    assert "PSEUDOLIFE_SHIM_ENGINE='python'" not in result.stderr
    assert "PSEUDOLIFE_SHIM_ENGINE=python" not in result.stderr and "to stay on it" not in result.stderr
    # Its removal commands, which the refusal points at, are relayed whole.
    assert ("Nothing was changed. The native client has no tunnel service command to manage that registration after "
            "the move. To move to the native client, first remove the autostart with the service manager: systemctl "
            "--user disable --now pseudolife-tunnel-dot.service && rm /home/u/.config/systemd/user/"
            "pseudolife-tunnel-dot.service") in result.stderr
    assert "(or, while this machine runs the Python client, with pseudolife-mcp tunnel service remove" in result.stderr
    assert "Remove the autostart with the command the line above names" in result.stderr


def test_a_v0270_hand_made_note_is_relayed_without_its_python_route(tmp_path):
    result = _run(tmp_path, "native_stage; echo STAGED", env={"STUB_TUNNEL_TEXT": V0270_NOTE, "STUB_TUNNEL_EXIT": "0"})
    assert result.returncode == 0, result.stdout + result.stderr
    assert "STAGED" in result.stdout
    assert "Disable it with: systemctl --user disable --now my-tunnel.service" in result.stderr
    assert result.stderr.count("my-tunnel.service can then be deleted.") == 1
    assert "keep the Python client" not in result.stderr and "PSEUDOLIFE_SHIM_ENGINE" not in result.stderr


def test_a_v0270_late_refusal_is_relayed_without_its_python_route(tmp_path):
    # runtime install itself refuses (its early check timed out, or the
    # release has none) with a release up to 0.27.0's wording: the route to
    # stay on the Python client goes, as from its --check; the rest stays.
    result = _run(tmp_path, 'native_stage; ensure_shim; echo "GONE ON"',
                  env={"STUB_REFUSE_TUNNEL_LATE": "1", "STUB_LATE_TEXT": V0270_REFUSAL})
    assert result.returncode == 2, result.stdout + result.stderr
    assert "PSEUDOLIFE_SHIM_ENGINE=python" not in result.stderr and "to stay on it" not in result.stderr
    assert "pseudolife-tunnel-dot.service-owner" in result.stderr, result.stderr
    assert "cannot be installed" in result.stderr


def test_antigravity_installer_repair(tmp_path, monkeypatch):
    tmp_path = tmp_path.resolve()
    # The Windows stress workflow supplies its candidate under the harness name.
    if REAL is None:
        candidate = os.environ.get("PSEUDOLIFE_RUST_BINARY")
        if not candidate:
            pytest.skip("requires the built native shim")
        monkeypatch.setattr("tests.test_installer_native_client.REAL", Path(candidate).resolve())
    from rust.ci import release_version
    from tests.client_credentials_fixture import write_token_file
    from tests.test_installer_existing_upgrade_native import _fixture_env
    from tests.user_path_guard import user_path_unchanged
    import json
    import secrets

    if os.name == "nt":
        from tests.test_installer_client_only_ps_native import _copy_repo
    else:
        from tests.test_installer_client_only_native import _copy_repo
    repo = _copy_repo(tmp_path)
    home = tmp_path / "home"
    env = installer_sandbox.layout(_fixture_env(tmp_path), tmp_path)
    launcher = Path(env["PSEUDOLIFE_SHIM_LAUNCHER"])
    version = release_version.read(ROOT)
    monkeypatch.setattr("tests.test_installer_native_client.VERSION", version)
    release = tmp_path / "release"
    _release(release, real=True)
    if os.name == "nt":
        env["PROCESSOR_ARCHITECTURE"] = os.environ["PROCESSOR_ARCHITECTURE"]
    system = [str(Path(env["SystemRoot"]) / "System32")] if os.name == "nt" else ["/usr/bin", "/bin"]
    env.update(PATH=os.pathsep.join([str(launcher.parent), *system]),
               PSEUDOLIFE_NATIVE_ARCHIVE_URL=str(release))
    config = home / ".gemini/config/mcp_config.json"
    config.parent.mkdir(parents=True)
    name = "pseudolife-memory"
    old = {"PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}
    entry = {"command": "pseudolife-mcp", "args": [], "env": old.copy()}
    original = {"mcpServers": {name: entry, "other": {"command": "other"}}, "keep": True}
    config.write_text(json.dumps(original), encoding="utf-8")
    token = tmp_path / "bank.token"
    secret = secrets.token_hex(24)
    write_token_file(token, secret)

    class Bank(BaseHTTPRequestHandler):
        def parse_request(self):
            parsed = super().parse_request()
            if parsed and self.headers.get("Authorization"):
                self.server.saw_credential = True
            return parsed

        def log_message(self, *args):
            pass

        def reply(self, payload, status=200):
            self.server.requests_received += 1
            data = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == "/health":
                return self.reply({"status": "ok", "version": version, "auth": True})
            for asset in release.iterdir():
                if self.path == "/" + asset.name:
                    self.send_response(200)
                    self.send_header("Content-Length", str(asset.stat().st_size))
                    self.end_headers()
                    with asset.open("rb") as source:
                        shutil.copyfileobj(source, self.wfile)
                    return
            if self.headers.get("Authorization") != "Bearer " + secret:
                return self.reply({}, 401)
            if self.path.startswith("/api/episodes?"):
                return self.reply([])
            if self.path.endswith("/coordination-start"):
                return self.reply("ready")
            if self.path.endswith("/context"):
                return self.reply({"bank_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "principal": "fixture"})
            return self.reply({}, 405)

        def do_POST(self):
            if self.headers.get("Authorization") != "Bearer " + secret:
                return self.reply({}, 401)
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
            if self.path.endswith("/register"):
                return self.reply({"agent_id": "fixture-agent", "credential": agent_key})
            if self.path.endswith("/context"):
                return self.reply({"bank_id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "principal": "fixture"})
            if self.path != "/mcp":
                return self.reply({"generation": 1, "pending_count": 0})
            method = body["method"]
            params = body.get("params", {})
            if method == "initialize":
                answer = {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
                          "serverInfo": {"name": "fixture", "version": version}}
            elif method == "tools/list":
                answer = {"tools": [{"name": "memory_agents", "inputSchema": {"type": "object"}}]}
            elif method == "tools/call":
                if not (params["name"] == "memory_agents" and params["arguments"]["action"] == "update"
                        and self.headers.get("X-PL-Writer") == "antigravity"
                        and self.headers.get("X-PL-Agent") == "fixture-agent"
                        and self.headers.get("X-PL-Agent-Key") == agent_key):
                    return self.reply({}, 403)
                answer = {"content": [{"type": "text", "text": "board updated"}]}
            else:
                return self.reply({}, 202)
            self.reply({"jsonrpc": "2.0", "id": body["id"], "result": answer})

    agent_key = secrets.token_hex(24)
    with ThreadingHTTPServer(("127.0.0.1", 0), Bank) as bank:
        bank.requests_received = 0
        threading.Thread(target=bank.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{bank.server_port}"
        try:
            if os.name == "nt":
                args = [shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-File",
                        str(repo / "ops/install-native.ps1"), "-ClientOnly", "-DaemonUrl", url,
                        "-TokenFile", str(token), "-ClientUpdateSchedule", "no", "-Yes", "-NoArt"]
            else:
                args = [BASH, str(repo / "ops/install-native.sh"), "--client-only", "--daemon-url",
                        url, "--token-file", str(token), "--client-update-schedule", "no", "--yes", "--no-art"]
            def install(client=None, expected=0):
                selection = ["-Client" if os.name == "nt" else "--client", client] if client else []
                with user_path_unchanged(home):
                    result = installer_sandbox.run(args + selection, env=env, root=tmp_path,
                                                   capture_output=True, text=True,
                                                   stdin=subprocess.DEVNULL, timeout=300)
                leaked = secret in result.stdout + result.stderr
                assert not leaked
                assert result.returncode == expected, result.stdout + result.stderr

            install()
            assert not (home / ".claude/CLAUDE.md").exists()
            entry["env"].update(PSEUDOLIFE_MCP_DAEMON_URL=url, PSEUDOLIFE_MCP_TOKEN_FILE=str(token))
            written = json.loads(config.read_bytes())
            assert written == original
            registered = written["mcpServers"][name]
            _update_board(registered, env, tmp_path)

            def update():
                return subprocess.run([str(REAL), "update", "--clients-only", "--tag", version,
                                       "--daemon-url", url, "--reinstall", "--json"],
                                      env={**env, "PSEUDOLIFE_NATIVE_ARCHIVE_URL": url,
                                           "PSEUDOLIFE_DOCKER": str(home / "missing-docker")},
                                      cwd=home, capture_output=True, text=True, timeout=300)

            # Only Antigravity can cause a runtime install. The guide's bare
            # command is managed here because PATH resolves it to the launcher.
            saved = config.read_bytes()
            registered["command"] = str(home / "independent-client")
            config.write_text(json.dumps(written), encoding="utf-8")
            foreign = config.read_bytes()
            result = update()
            assert json.loads(result.stdout)["clients"]["shim"]["state"] == "unmanaged"
            assert config.read_bytes() == foreign
            config.write_bytes(saved)
            registered["command"] = "pseudolife-mcp"
            result = update()
            assert result.returncode == 0, result.stdout + result.stderr
            updated = json.loads(result.stdout)["clients"]["shim"]
            assert updated["state"] == "installed:" + version
            assert updated["registrations"][0]["client"] == "antigravity"
            assert Path(updated["runtime"]).is_dir()
            assert config.read_bytes() == saved
            # Only Antigravity is registered. Hold the same setup lock as
            # the publisher, then leave identical intent behind on exit.
            live = config.parent / ".client-native-backup-33333333-3333-4333-8333-333333333333"
            live.mkdir()
            with (config.parent / ".pseudolife-setup.lock").open("r+b") as lock:
                if os.name == "nt":
                    import msvcrt
                    msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
                else:
                    import fcntl
                    fcntl.flock(lock, fcntl.LOCK_EX)
                (live / "antigravity.intent").write_bytes(b"1")
                busy = json.loads(update().stdout)["clients"]["shim"]
            abandoned = json.loads(update().stdout)["clients"]["shim"]
            assert config.read_bytes() == saved
            live.rename(tmp_path / "interrupted")
            if os.name == "nt":
                # The CRT reader allows reads and writes but denies deletion.
                # Wait for a second attempt before releasing it, so a lucky
                # first replacement cannot satisfy the retry assertion.
                import concurrent.futures
                import time
                repair = [str(launcher), "installer", "credentials", "antigravity",
                          "--command", str(launcher), "--config", str(config), "--daemon-url", url,
                          "--token-file", str(token)]
                for _ in range(2):
                    entry["env"] = old.copy()
                    config.write_text(json.dumps(original), encoding="utf-8")
                    prior = set(config.parent.glob(".client-native-backup-*"))
                    with concurrent.futures.ThreadPoolExecutor(1) as pool:
                        with config.open("rb"):
                            attempt = pool.submit(subprocess.run, repair, env=env, capture_output=True, timeout=30)
                            while not attempt.done():
                                if len(set(config.parent.glob(".client-native-backup-*")) - prior) >= 2:
                                    break
                                time.sleep(0.01)
                        assert attempt.result().returncode == 0
                    assert len(set(config.parent.glob(".client-native-backup-*")) - prior) >= 2
                    assert json.loads(config.read_bytes()) == written
                    assert subprocess.run(repair, env=env, capture_output=True, timeout=30).returncode == 0
            assert busy["state"] == abandoned["state"] == "failed"
            assert "in progress" in busy["detail"] and "restore" not in busy["detail"], busy
            assert "Interrupted Antigravity recovery" in abandoned["detail"]
            # Unknown pins prohibit pruning, but another managed client's
            # update must still be possible during an Antigravity save.
            gemini = home / ".gemini/settings.json"
            gemini.write_text(json.dumps({"mcpServers": {name: {"command": str(launcher)}}}), encoding="utf-8")
            config.write_bytes(b"{")
            result = update()
            isolated = json.loads(result.stdout)["clients"]["shim"]
            assert isolated["state"] == "installed:" + version
            assert isolated["registrations"][0]["client"] == "gemini"
            assert config.read_bytes() == b"{"
            # Replay a save racing the installer. Only recovery evidence
            # names this real runtime once the replacement becomes active.
            runtime = Path(isolated["runtime"])
            executable = runtime / ("pseudolife-mcp.exe" if os.name == "nt" else "pseudolife-mcp")
            assert executable.is_file()
            pin = json.dumps({"mcpServers": {name: {"command": str(executable)}}, "keep": 2}).encode()
            recovery = config.parent / ".client-native-backup-22222222-2222-4222-8222-222222222222"
            recovery.mkdir()
            (recovery / "antigravity.intent").write_bytes(b"1")
            (recovery / "observed").write_bytes(json.dumps({"keep": 1}).encode())
            repair = [str(launcher), "installer", "credentials", "antigravity",
                      "--command", str(launcher), "--config", str(config), "--daemon-url", url,
                      "--token-file", str(token)]
            outcomes = []
            for phase, active, copies in (
                ("prepared", pin, {"pending": saved}),
                ("exchange", saved, {"pending": pin}),
                ("backup", saved, {"previous": pin}),
                ("contested", None, {"previous": pin, "contested": saved}),
                ("later", saved, {"previous": pin, "contested": saved}),
            ):
                if active is None:
                    config.rename(tmp_path / "removed-live.json")
                else:
                    config.write_bytes(active)
                for key, value in copies.items():
                    (recovery / key).write_bytes(value)
                if phase == "backup":
                    (recovery / "pending").rename(tmp_path / "exchanged.json")
                retry = subprocess.run(repair, env=env, capture_output=True, timeout=30)
                result = update()
                other = json.loads(result.stdout)["clients"]["shim"]
                assert other["state"] == "installed:" + version
                assert other["registrations"][0]["client"] == "gemini"
                assert all((recovery / key).read_bytes() == value for key, value in copies.items())
                # The prune's own words last, so a failure says what it met.
                outcomes.append((phase, retry.returncode, executable.is_file(),
                                 "recovery" in str(other["pruned"]["error"]),
                                 config.read_bytes() == active if config.exists() else active is None,
                                 other["pruned"]["error"]))
            recovery.rename(tmp_path / "resolved")
            config.write_bytes(saved)
            assert subprocess.run(repair, env=env, capture_output=True, timeout=30).returncode == 0
            assert config.read_bytes() == saved
            last = json.loads(update().stdout)["clients"]["shim"]
            assert last["state"] == "installed:" + version
            # As text: pytest shortens other values, and the reason with them.
            assert not runtime.exists(), str(last["pruned"])
            assert all(row[1:5] == (1, True, True, True) for row in outcomes), str(outcomes)
            gemini.rename(tmp_path / "gemini.json")
            config.write_bytes(saved)

            # Complete registrations, including host options, stay byte-identical.
            registered["disabled"] = False
            config.write_text(json.dumps(written), encoding="utf-8")
            complete = config.read_bytes()
            install("antigravity")
            assert config.read_bytes() == complete

            # Explicit selection of a different client excludes Antigravity.
            entry["env"] = old
            config.write_text(json.dumps(original), encoding="utf-8")
            declined = config.read_bytes()
            install("generic")
            assert config.read_bytes() == declined

            # The helper must not visit an unselected endpoint or supply it a credential.
            helper = [str(launcher), "installer", "credentials", "antigravity",
                      "--command", str(launcher), "--config", str(config), "--daemon-url", url]
            baseline = bank.requests_received
            for partial in ({"PSEUDOLIFE_MCP_DAEMON_URL": url.replace("127.0.0.1", "localhost")},
                            {"PSEUDOLIFE_MCP_TOKEN_FILE": str(token)},
                            {"PSEUDOLIFE_MCP_DAEMON_URL": ""},
                            {"pseudolife_mcp_daemon_url": url},
                            {"PSEUDOLIFE_MCP_DAEMON_URL": url,
                             "PSEUDOLIFE_MCP_TOKEN_FILE": str(tmp_path / "missing.token")},
                            {"PSEUDOLIFE_MCP_DAEMON_URL": url.replace("127.0.0.1", "localhost"),
                             "PSEUDOLIFE_MCP_TOKEN_FILE": str(token)}):
                entry["env"] = {**old, **partial}
                config.write_text(json.dumps(original), encoding="utf-8")
                before = config.read_bytes()
                refused = subprocess.run([*helper, "--token-file", str(token)], env=env,
                                         capture_output=True, timeout=30)
                assert refused.returncode == 1
                assert config.read_bytes() == before
            assert bank.requests_received == baseline
            entry["env"] = {**old, "PSEUDOLIFE_MCP_TOKEN_FILE": str(token)}
            config.write_text(json.dumps(original), encoding="utf-8")
            before = config.read_bytes()
            refused = subprocess.run([*helper[:-1], "http://127.0.0.1:8765", "--token-file", str(token)],
                                     env=env, capture_output=True, timeout=30)
            assert refused.returncode == 1
            assert config.read_bytes() == before

            config.write_bytes(b"{")
            install("antigravity", expected=5)
            assert config.read_bytes() == b"{"
            config.write_bytes(declined)
            install("antigravity")
            _update_board(json.loads(config.read_bytes())["mcpServers"][name], env, tmp_path)

            config.rename(tmp_path / "saved.json")
            install()
            fresh = json.loads(config.read_bytes())["mcpServers"][name]
            assert Path(fresh["command"]) == launcher
            assert fresh["env"] == registered["env"]
            _update_board(fresh, env, tmp_path)
            # Local installs create their own file. Simulate interruption
            # after publication of that file, before the config is written.
            config.rename(tmp_path / "fresh.json")
            local = home / ".pseudolife-mcp/antigravity-local.token"
            local.parent.mkdir(exist_ok=True)
            local_args = [*helper, "--path", str(local)]
            local_env = {**env, "PSEUDOLIFE_INSTALLER_TOKEN": secret}
            for attempt in range(2):
                if attempt:
                    config.rename(tmp_path / "before-retry.json")
                local_run = subprocess.run(local_args, env=local_env, capture_output=True, timeout=30)
                assert local_run.returncode == 0
                leaked = secret.encode() in config.read_bytes() + local_run.stdout + local_run.stderr
                assert not leaked
            local_entry = json.loads(config.read_bytes())["mcpServers"][name]
            _update_board(local_entry, env, tmp_path)
            def local_install():
                return subprocess.run(local_args, env=local_env, capture_output=True, timeout=30)

            for loss in range(2):
                old_path = Path(local_entry["env"]["PSEUDOLIFE_MCP_TOKEN_FILE"])
                old_path.rename(tmp_path / f"lost-{loss}.token")
                # The path alone conveys no authority to supply a new token.
                marker = old_path.with_suffix(".owner")
                retained = tmp_path / f"owner-{loss}"
                marker.rename(retained)
                untouched = config.read_bytes()
                assert local_install().returncode == 1
                assert config.read_bytes() == untouched and not old_path.exists()
                retained.rename(marker)
                assert local_install().returncode == 0
                repaired = config.read_bytes()
                # Replay the durable state if the competing save wins after
                # token publication. It still refers to the absent old file.
                with ThreadingHTTPServer(("127.0.0.1", 0), Bank) as wrong:
                    wrong.requests_received = 0
                    wrong.saw_credential = False
                    threading.Thread(target=wrong.serve_forever, daemon=True).start()
                    try:
                        local_entry["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] = f"http://127.0.0.1:{wrong.server_port}"
                        config.write_text(json.dumps({"mcpServers": {name: local_entry}}), encoding="utf-8")
                        assert local_install().returncode == 1
                        stale = json.loads(config.read_bytes())["mcpServers"][name]
                        _update_board(stale, env, tmp_path, missing=not old_path.exists())
                        assert not wrong.saw_credential
                    finally:
                        wrong.shutdown()
                assert not old_path.exists()
                config.write_bytes(repaired)
                assert local_install().returncode == 0
                assert config.read_bytes() == repaired
                local_entry = json.loads(repaired)["mcpServers"][name]
                _update_board(local_entry, env, tmp_path)

            # Replay an interrupted restore after moving aside the live file.
            recovery = config.parent / ".client-native-backup-11111111-1111-4111-8111-111111111111"
            recovery.mkdir()
            (recovery / "previous").write_bytes(declined)
            config.rename(recovery / "contested")
            interrupted = local_install()
            assert interrupted.returncode == 1 and b"contested" in interrupted.stdout
            assert not config.exists()
            config.write_bytes(declined)
            assert local_install().returncode == 1
            assert config.read_bytes() == declined
            assert (recovery / "previous").read_bytes() == declined
            assert (recovery / "contested").read_bytes() == repaired
            recovery.rename(tmp_path / "retained-copies")
            assert local_install().returncode == 0
            _update_board(json.loads(config.read_bytes())["mcpServers"][name], env, tmp_path)
            config.parent.rename(tmp_path / "saved-dir")
            install()
            assert not config.parent.exists()
        finally:
            bank.shutdown()


def test_the_guides_steps_set_antigravity_up_again(tmp_path, monkeypatch):
    """When the bank refuses Antigravity's login, a line names the command for a
    new one, which `tests/app_logins.rs` runs and the providers guide repeats.
    The guide's numbered steps are for an entry that `connect` leaves alone.
    Their command, run as it is printed, connects it again, and so it does the
    next time (one command for each platform; `invite` belongs on the bank's
    computer and is not run here)."""
    import json
    import secrets

    from rust.ci import release_version
    from tests.client_credentials_fixture import write_token_file
    from tests.test_installer_existing_upgrade_native import _fixture_env

    if os.name == "nt":
        from tests.test_installer_client_only_ps_native import _copy_repo
    else:
        from tests.test_installer_client_only_native import _copy_repo
    tmp_path = tmp_path.resolve()
    if REAL is None:
        candidate = os.environ.get("PSEUDOLIFE_RUST_BINARY")
        if not candidate:
            pytest.skip("requires the built native shim")
        monkeypatch.setattr("tests.test_installer_native_client.REAL", Path(candidate).resolve())
    version = release_version.read(ROOT)
    monkeypatch.setattr("tests.test_installer_native_client.VERSION", version)
    repo = _copy_repo(tmp_path)
    front = "ops/install.ps1" if os.name == "nt" else "ops/install.sh"
    shutil.copy2(ROOT / front, repo / front)
    env = installer_sandbox.layout(_fixture_env(tmp_path), tmp_path)
    home = tmp_path / "home"
    launcher = Path(env["PSEUDOLIFE_SHIM_LAUNCHER"])
    release = tmp_path / "release"
    _release(release, real=True)
    system = ["/usr/bin", "/bin"]
    if os.name == "nt":
        env["PROCESSOR_ARCHITECTURE"] = os.environ["PROCESSOR_ARCHITECTURE"]
        system = [str(Path(env["SystemRoot"]) / "System32")]
    env.update(PATH=os.pathsep.join([str(launcher.parent), *system]), PSEUDOLIFE_NATIVE_ARCHIVE_URL=str(release),
               PSEUDOLIFE_DOCKER=str(home / "missing-docker"))
    config = home / ".gemini/config/mcp_config.json"
    config.parent.mkdir(parents=True)
    name, code = "pseudolife-memory", "ABCD-EFGH-JKMN"
    known = {}  # The bank's names, each with the hash of its one token.

    class Bank(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self, status, value):
            data = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            token = self.headers.get("Authorization", "").removeprefix("Bearer ")
            who = [who for who, held in known.items() if held == hashlib.sha256(token.encode()).hexdigest()]
            if self.path == "/health":
                self.answer(200, {"status": "ok", "version": version, "auth": True})
            elif not who:
                self.answer(401, {"error": "unauthorized"})
            elif self.path == "/api/coordination/context":
                self.answer(200, {"bank_id": "b", "principal": who[0]})
            else:
                self.answer(200, {"episodes": [], "entries": []})

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if self.path != "/api/pair":
                self.answer(401, {"error": "unauthorized"})
                return
            known[guest] = body["token_sha256"]
            self.answer(200, {"principal": guest, "tier": None, "bank": None})

    with ThreadingHTTPServer(("127.0.0.1", 0), Bank) as bank:
        threading.Thread(target=bank.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{bank.server_port}"

        def entry():
            return json.loads(config.read_text(encoding="utf-8"))["mcpServers"][name]["env"]

        def token():
            return Path(entry()["PSEUDOLIFE_MCP_TOKEN_FILE"]).read_text(encoding="utf-8").strip()

        def logins():
            result = subprocess.run([str(REAL), "installer", "app-logins"], env=env, cwd=home,
                                    capture_output=True, text=True, timeout=60)
            return result.stdout + result.stderr

        try:
            lost = home / ".pseudolife-mcp/antigravity.token"
            lost.parent.mkdir(exist_ok=True)
            write_token_file(lost, secrets.token_hex(24))
            other = {"command": "other"}
            config.write_text(json.dumps({"mcpServers": {"other": other, name: {
                "command": str(launcher), "env": {
                    "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1",
                    "PSEUDOLIFE_MCP_DAEMON_URL": url, "PSEUDOLIFE_MCP_TOKEN_FILE": str(lost)}}}}),
                encoding="utf-8")
            guide = (ROOT / "docs/guide/providers.md").read_text(encoding="utf-8")
            printed = {"nt": r"# Windows: (ops\\install\.ps1 .*-Client antigravity -PairingCode .*)",
                       "posix": r"(ops/install\.sh .*--client antigravity --pairing-code .*)"}[os.name]
            (command,) = re.findall(printed, guide)
            for guest in ("laptop-a", "laptop-b"):
                if guest == "laptop-a":  # Later its file lies in the bank's folder, which is not asked about again.
                    said = logins()
                    again = "pseudolife-mcp connect {} --read-code --client antigravity"
                    assert again.format(url) in said and again.format("<address>") in guide, said
                # Step 1: the entry goes, the other servers stay.
                config.write_text(json.dumps({"mcpServers": {"other": other}}), encoding="utf-8")
                # Step 2, and nothing asks.
                line = command.replace("<url>", url).replace("<code>", code).replace("<new-name>", guest)
                assert "<" not in line, line
                if os.name == "nt":
                    line = line.replace("$HOME", str(home)).replace("ops\\", f"& '{repo}\\ops\\", 1)
                    line = line.replace(".ps1 ", ".ps1' ", 1) + " -ClientUpdateSchedule no -Yes -NoArt"
                    args = [shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command",
                            line + "; exit $LASTEXITCODE"]
                else:
                    args = [BASH, "-c", f"cd '{repo}' && {line} --client-update-schedule no --yes --no-art"]
                result = installer_sandbox.run(args, env=env, root=tmp_path, capture_output=True, text=True,
                                               stdin=subprocess.DEVNULL, timeout=300)
                output = result.stdout + result.stderr
                assert result.returncode == 0, output
                assert entry()["PSEUDOLIFE_MCP_DAEMON_URL"] == url
                assert hashlib.sha256(token().encode()).hexdigest() == known[guest]
                assert token() not in output
                assert json.loads(config.read_text(encoding="utf-8"))["mcpServers"]["other"] == other
                # The next update has nothing to complain about, and it works on.
                assert "--client antigravity" not in logins()
                assert hashlib.sha256(token().encode()).hexdigest() == known[guest]
                del known[guest]
        finally:
            bank.shutdown()


def test_an_empty_antigravity_config_holds_no_settings(tmp_path, monkeypatch):
    """Antigravity leaves `mcp_config.json` empty until the first server is
    added: setup writes its entry and `update` goes on (#2538). A custom entry
    gets a text whose steps work as printed."""
    import json
    import secrets

    from rust.ci import release_version
    from tests.client_credentials_fixture import write_token_file
    from tests.test_installer_existing_upgrade_native import _fixture_env
    import time

    if os.name == "nt":
        from tests.test_installer_client_only_ps_native import _copy_repo
    else:
        from tests.test_installer_client_only_native import _copy_repo
    tmp_path = tmp_path.resolve()
    if REAL is None:
        candidate = os.environ.get("PSEUDOLIFE_RUST_BINARY")
        if not candidate:
            pytest.skip("requires the built native shim")
        monkeypatch.setattr("tests.test_installer_native_client.REAL", Path(candidate).resolve())
    version = release_version.read(ROOT)
    monkeypatch.setattr("tests.test_installer_native_client.VERSION", version)
    repo = _copy_repo(tmp_path)
    env = installer_sandbox.layout(_fixture_env(tmp_path), tmp_path)
    home = tmp_path / "home"
    launcher = Path(env["PSEUDOLIFE_SHIM_LAUNCHER"])
    release = tmp_path / "release"
    _release(release, real=True)
    system = ["/usr/bin", "/bin"]
    if os.name == "nt":
        env["PROCESSOR_ARCHITECTURE"] = os.environ["PROCESSOR_ARCHITECTURE"]
        system = [str(Path(env["SystemRoot"]) / "System32")]
    env.update(PATH=os.pathsep.join([str(launcher.parent), *system]), PSEUDOLIFE_NATIVE_ARCHIVE_URL=str(release))
    config = home / ".gemini/config/mcp_config.json"
    config.parent.mkdir(parents=True)
    gemini = home / ".gemini/settings.json"
    token = tmp_path / "bank.token"
    secret = secrets.token_hex(24)
    write_token_file(token, secret)
    name = "pseudolife-memory"

    class Bank(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            asset = release / self.path.lstrip("/")
            if self.path == "/health":
                status, data = 200, json.dumps({"status": "ok", "version": version, "auth": True}).encode()
            elif self.path.count("/") == 1 and asset.is_file():
                status, data = 200, asset.read_bytes()
            else:
                status, data = (200, b"[]") if self.headers.get("Authorization") == f"Bearer {secret}" else (401, b"{}")
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Bank) as bank:
        threading.Thread(target=bank.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{bank.server_port}"

        def update():
            result = subprocess.run([str(REAL), "update", "--clients-only", "--tag", version, "--daemon-url", url,
                                     "--reinstall", "--json"],
                                    env={**env, "PSEUDOLIFE_NATIVE_ARCHIVE_URL": url,
                                         "PSEUDOLIFE_DOCKER": str(home / "missing-docker")},
                                    cwd=home, capture_output=True, text=True, timeout=300)
            return result.returncode, json.loads(result.stdout)["clients"]["shim"]

        def install(expected=0):
            """The whole installer for Antigravity alone; what it printed."""
            if os.name == "nt":
                args = [shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-File",
                        str(repo / "ops/install-native.ps1"), "-ClientOnly", "-DaemonUrl", url, "-TokenFile",
                        str(token), "-Client", "antigravity", "-ClientUpdateSchedule", "no", "-Yes", "-NoArt"]
            else:
                args = [BASH, str(repo / "ops/install-native.sh"), "--client-only", "--daemon-url", url,
                        "--token-file", str(token), "--client", "antigravity", "--client-update-schedule", "no",
                        "--yes", "--no-art"]
            result = installer_sandbox.run(args, env=env, root=tmp_path, capture_output=True, text=True,
                                           stdin=subprocess.DEVNULL, timeout=300)
            output = result.stdout + result.stderr
            leaked = secret in output
            assert not leaked
            assert result.returncode == expected, output
            return output

        def entry():
            return json.loads(config.read_text(encoding="utf-8"))["mcpServers"][name]

        def leave(blank, age=60):
            """The file as Antigravity left it `age` seconds ago."""
            config.write_bytes(blank)
            os.utime(config, (time.time() - age,) * 2)

        def step():
            result = subprocess.run(
                [str(REAL), "installer", "credentials", "antigravity", "--command", str(launcher), "--config",
                 str(config), "--daemon-url", url, "--token-file", str(token)],
                env=env, capture_output=True, text=True, timeout=30)
            return json.loads(result.stdout)

        try:
            # Emptied this moment: Antigravity can be saving its servers. (Its
            # time lies ahead, so that a slow machine sees it the same way.)
            leave(b"", age=-3600)
            assert step()["status"] == "failed" and config.read_bytes() == b""
            mark = b"\xef\xbb\xbf"
            for blank in (b"", b" \r\n\t", mark, mark + b"\n"):
                # No other app: nothing is registered, and nothing failed.
                leave(blank)
                code, shim = update()
                assert (code, shim["state"]) == (0, "not-registered"), (blank, shim)
                assert config.read_bytes() == blank
                assert step() == {"status": "registered"}, blank
                assert entry()["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] == url
            # With another app, the unused runtimes can go as well.
            gemini.write_text(json.dumps({"mcpServers": {name: {"command": str(launcher)}}}), encoding="utf-8")
            leave(b"")
            code, shim = update()
            assert (code, shim["state"]) == (0, "installed:" + version), shim
            assert not shim["pruned"].get("error"), shim
            # Not while the entry that names one may be on its way back.
            leave(b"", age=-3600)
            code, shim = update()
            assert (code, shim["state"]) == (0, "installed:" + version), shim
            assert "not valid JSON" in str(shim["pruned"]["error"]), shim
            # Another app's empty file can be a damaged one.
            gemini.write_bytes(b"")
            assert update()[1]["state"] == "failed"
            gemini.unlink()
            # Something else that is no JSON is still refused.
            config.write_bytes(b"{")
            assert update()[1]["state"] == "failed"

            leave(b"")
            assert "Google Antigravity: registered" in install()
            assert Path(entry()["command"]) == launcher

            data = json.loads(config.read_text(encoding="utf-8"))
            data["mcpServers"]["other"] = {"command": "other"}
            data["mcpServers"][name]["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] = "http://127.0.0.1:9"
            config.write_text(json.dumps(data), encoding="utf-8")
            custom = config.read_bytes()
            output = install(5)
            assert "This needs you:" in output and "Apps set up" not in output
            assert "It names another address, which may be another bank. For Antigravity to use this one, remove the pseudolife-memory entry" in output
            assert "then rerun" not in output, output
            assert config.read_bytes() == custom
            # Without a readable address nobody can say where it leads.
            data["mcpServers"][name]["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] = "${BANK}"
            config.write_text(json.dumps(data), encoding="utf-8")
            output = install()
            assert "The installer cannot check this for you:" in output and "This needs you:" not in output
            assert "Nothing to do if Antigravity reaches your bank. Otherwise remove the pseudolife-memory entry" in output
            # As printed: without the entry, the installer again.
            del data["mcpServers"][name]
            config.write_text(json.dumps(data), encoding="utf-8")
            assert "Google Antigravity: registered" in install()
            assert entry()["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] == url
        finally:
            bank.shutdown()


@pytest.mark.parametrize("state", ["started", "with-other-servers", "never-started", "with-its-own-entry"])
def test_t3_codes_antigravity_gets_its_entry_without_being_named(tmp_path, monkeypatch, state):
    """T3 Code's own Antigravity, where Antigravity itself was never opened
    (#2752): an install that names no app registers it, a rerun changes
    nothing, and `doctor` and `update` name it only while it has no entry."""
    import json
    import secrets
    import time

    from rust.ci import release_version
    from tests.client_credentials_fixture import write_token_file
    from tests.test_installer_existing_upgrade_native import _fixture_env

    if os.name == "nt":
        from tests.test_installer_client_only_ps_native import _copy_repo
    else:
        from tests.test_installer_client_only_native import _copy_repo
    tmp_path = tmp_path.resolve()
    if REAL is None:
        candidate = os.environ.get("PSEUDOLIFE_RUST_BINARY")
        if not candidate:
            pytest.skip("requires the built native shim")
        monkeypatch.setattr("tests.test_installer_native_client.REAL", Path(candidate).resolve())
    version = release_version.read(ROOT)
    monkeypatch.setattr("tests.test_installer_native_client.VERSION", version)
    repo = _copy_repo(tmp_path)
    env = installer_sandbox.layout(_fixture_env(tmp_path), tmp_path)
    home = tmp_path / "home"
    launcher = Path(env["PSEUDOLIFE_SHIM_LAUNCHER"])
    release = tmp_path / "release"
    _release(release, real=True)
    system = ["/usr/bin", "/bin"]
    if os.name == "nt":
        env["PROCESSOR_ARCHITECTURE"] = os.environ["PROCESSOR_ARCHITECTURE"]
        system = [str(Path(env["SystemRoot"]) / "System32")]
    env.update(PATH=os.pathsep.join([str(launcher.parent), *system]), PSEUDOLIFE_NATIVE_ARCHIVE_URL=str(release))
    token, secret, name = tmp_path / "bank.token", secrets.token_hex(24), "pseudolife-memory"
    write_token_file(token, secret)
    config = home / ".gemini/config/mcp_config.json"
    assert not config.parent.exists()
    own = home / ".t3/userdata/providers/antigravity/0123/config/mcp_config.json"
    own.parent.mkdir(parents=True)
    if state != "never-started":
        own.write_text("" if state == "started" else json.dumps(
            {"mcpServers": {"other" if state == "with-other-servers" else name: {"command": "its-own"}}}), encoding="utf-8")
        os.utime(own, (time.time() - 60,) * 2)

    class Bank(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            asset = release / self.path.lstrip("/")
            if self.path == "/health":
                status, data = 200, json.dumps({"status": "ok", "version": version, "auth": True}).encode()
            elif self.path.count("/") == 1 and asset.is_file():
                status, data = 200, asset.read_bytes()
            else:
                status, data = (200, b"[]") if self.headers.get("Authorization") == f"Bearer {secret}" else (401, b"{}")
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Bank) as bank:
        threading.Thread(target=bank.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{bank.server_port}"
        away = {**env, "PSEUDOLIFE_NATIVE_ARCHIVE_URL": url, "PSEUDOLIFE_DOCKER": str(home / "missing-docker"),
                "PSEUDOLIFE_MCP_DAEMON_URL": url, "PSEUDOLIFE_MCP_TOKEN_FILE": str(token)}

        def says(*command):
            result = subprocess.run([str(REAL), *command], env=away, cwd=home, capture_output=True,
                                    text=True, timeout=300)
            return json.loads(result.stdout)

        def named():
            """What doctor and update say of it; neither calls it a failure."""
            report = says("update", "--clients-only", "--tag", version, "--daemon-url", url, "--reinstall",
                          "--json")
            row = report["clients"].get("antigravity")
            assert report["clients"]["ok"] is True and (row is None or row["state"] == "not-connected"), report
            line = says("doctor").get("antigravity")
            assert (row or {}).get("detail") == line, (row, line)
            return line

        def install():
            if os.name == "nt":
                args = [shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-File",
                        str(repo / "ops/install-native.ps1"), "-ClientOnly", "-DaemonUrl", url, "-TokenFile",
                        str(token), "-ClientUpdateSchedule", "no", "-Yes", "-NoArt", "-Instructions", "skip"]
            else:
                args = [BASH, str(repo / "ops/install-native.sh"), "--client-only", "--daemon-url", url,
                        "--token-file", str(token), "--client-update-schedule", "no", "--yes", "--no-art",
                        "--instructions", "skip"]
            result = installer_sandbox.run(args, env=env, root=tmp_path, capture_output=True, text=True,
                                           stdin=subprocess.DEVNULL, timeout=300)
            output = result.stdout + result.stderr
            leaked = secret in output
            assert not leaked
            assert result.returncode == 0, output
            return output

        try:
            if state in ("never-started", "with-its-own-entry"):
                assert named() is None
                assert "clients=generic" in install() and not config.parent.exists()
                assert named() is None
                return
            assert "here, in T3 Code" in named()
            output = install()
            assert "clients=antigravity" in output and "Google Antigravity: registered" in output
            entry = json.loads(config.read_text(encoding="utf-8"))["mcpServers"][name]
            assert Path(entry["command"]) == launcher
            assert entry["env"]["PSEUDOLIFE_MCP_DAEMON_URL"] == url
            # What the entry changes there is said once, at the end.
            price = "T3 Code writes no thread titles or commit messages with a Google model"
            assert price in output
            if state == "with-other-servers":
                # T3 Code takes the entry over into an empty file only.
                own_file = "T3 Code has settings of its own for Google Antigravity, without a Pseudolife entry: "
                assert own_file + str(own) in output and own_file + str(own) in named()
                again = install()
                assert own_file + str(own) in again and price not in again
                return
            # T3 Code's next start links or copies the file into its own folder.
            own.unlink()
            if os.name == "nt":
                shutil.copy2(config, own)
            else:
                own.symlink_to(config)
            before = config.read_bytes()
            assert named() is None
            again = install()
            assert "Google Antigravity" in again and "T3 Code" not in again, again
            assert config.read_bytes() == before
            assert named() is None
        finally:
            bank.shutdown()


def _update_board(registered, env, root, missing=False):
    import json
    import queue

    replies = queue.Queue()
    assert not {"PSEUDOLIFE_MCP_DAEMON_URL", "PSEUDOLIFE_MCP_TOKEN_FILE", "PSEUDOLIFE_MCP_TOKEN"} & env.keys()
    assert registered["env"]["PSEUDOLIFE_MCP_DAEMON_URL"].startswith("http://127.0.0.1:")
    assert "PSEUDOLIFE_MCP_TOKEN_FILE" in registered["env"]
    command = shutil.which(registered["command"], path=env["PATH"])
    assert command and Path(command).samefile(env["PSEUDOLIFE_SHIM_LAUNCHER"])
    with subprocess.Popen([command, *registered["args"]], cwd=root,
                          env={**env, **registered["env"]}, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE if missing else subprocess.DEVNULL,
                          text=True) as shim:
        if missing:
            try:
                _, errors = shim.communicate(json.dumps({"jsonrpc": "2.0", "method": "initialize",
                                                        "id": 1, "params": {}}) + "\n", timeout=30)
            except subprocess.TimeoutExpired:
                shim.kill()
                raise
            assert shim.returncode != 0 and "credential file is missing" in errors
            return
        def read():
            for line in shim.stdout:
                replies.put(json.loads(line))

        def request(method, params, number=None):
            message = {"jsonrpc": "2.0", "method": method, "params": params}
            if number:
                message["id"] = number
            print(json.dumps(message), file=shim.stdin, flush=True)
            if number:
                while True:
                    response = replies.get(timeout=30)
                    if response.get("id") == number:
                        assert "result" in response, response["error"]["message"]
                        return response["result"]

        threading.Thread(target=read, daemon=True).start()
        try:
            request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                   "clientInfo": {"name": "fixture", "version": "1"}}, 1)
            request("notifications/initialized", {})
            result = request("tools/call", {"name": "memory_agents",
                                           "arguments": {"action": "update", "status": "fixture"}}, 2)
            assert result["content"][0]["text"] == "board updated"
        finally:
            shim.stdin.close()
            try:
                shim.wait(timeout=10)
            except subprocess.TimeoutExpired:
                shim.kill()
                raise
