"""A fake native client for installer tests that run sliced installer code.

The installers' shim helpers (``ensure_shim`` / ``Install-ShimOnce`` and the
registration move) call the native-client block's ``native_install`` /
``Install-NativeClient`` and ``native_installed_launcher`` /
``Get-NativeInstalledLauncher``. A test that slices the helpers without the
block defines these stand-ins after the slice. Environment:

- ``FAKE_NATIVE_EXIT``: ``0`` (default) installs; anything else fails.
- ``FAKE_LAUNCHER``: where the stub launcher is written and found.
- ``FAKE_MIGRATE_EXIT``: the launcher's ``installer migrate-registrations
  --client X`` reports ``moved X ...`` for ``0``, ``X already runs the native
  client ...`` for ``4``, ``X needs a new entry: ...`` for ``5`` (the file
  that it starts is gone), and otherwise (default ``3``) that it left the
  registration alone, as the real step does for a bare or custom command.
- ``FAKE_KEEP_LAUNCHER``: set, a launcher the test already wrote at
  ``FAKE_LAUNCHER`` is kept (a test's own stub that answers ``connect`` or
  ``pair``) instead of being replaced by the stub launcher.
- ``CALL_LOG``: ``native|install`` and ``launcher|<args>`` lines go here.

The real block is tested in ``test_installer_native_client.py`` and
``test_installer_native_client_ps.py``; the real moves in
``rust/shim/tests/cli_installer_contract.rs``.
"""
from __future__ import annotations

import sys
from pathlib import Path

from tests.installer_protocol import LEVEL
from tests.native_helper_standin import native_binary

# The stand-in runs the native client for the steps whose Python helper is
# gone. A fixture environment does not carry PSEUDOLIFE_NATIVE_TEST_BINARY,
# so the build this process resolved is handed to it explicitly.
_STANDIN_BINARY = native_binary()
_BINARY_SH = f'PSEUDOLIFE_NATIVE_TEST_BINARY="{_STANDIN_BINARY.as_posix()}" ' if _STANDIN_BINARY else ""
# For a fixture launcher that runs the stand-in itself (`VAR=value exec ...`).
STANDIN_ENV_SH = _BINARY_SH
_BINARY_PS = ("    $env:PSEUDOLIFE_NATIVE_TEST_BINARY = '" + str(_STANDIN_BINARY).replace("'", "''") + "'\n"
              if _STANDIN_BINARY else "")

_STANDIN = (Path(__file__).resolve().parent / "native_helper_standin.py").as_posix()
_PYTHON = Path(sys.executable).as_posix()

# The installers' `native_helper` / `Invoke-NativeHelper` (one installer step
# of the verified native client), answered by the Python helper each step
# replaced: see native_helper_standin.py. Included in BASH and POWERSHELL.
# A slice without the native block also gets a staging step that has
# already succeeded (the loopback test stages on first use).
HELPER_SH = f'''
native_helper() {{ {_BINARY_SH}"{_PYTHON}" "{_STANDIN}" "$repo" "$@"; }}
declare -F native_stage >/dev/null || native_stage() {{ :; }}
'''
HELPER_PS = f'''
function Invoke-NativeHelper {{
{_BINARY_PS}    if ($MyInvocation.ExpectingInput) {{ $input | & "{_PYTHON}" "{_STANDIN}" $repo @args }}
    else {{ & "{_PYTHON}" "{_STANDIN}" $repo @args }}
}}
if (-not (Get-Command Initialize-NativeClient -ErrorAction SilentlyContinue)) {{
    function Initialize-NativeClient {{ }}
}}
'''

# The launcher the stub install writes (POSIX shell).
LAUNCHER_SH = r'''#!/bin/sh
printf 'launcher|%s\n' "$*" >>"${CALL_LOG:-/dev/null}"
if [ "$1" = installer ] && [ "$2" = migrate-registrations ]; then
    case "${FAKE_MIGRATE_EXIT:-3}" in
        0) echo "moved $4 to the native client at $0 (each changed file has a private backup)" ;;
        4) echo "$4 already runs the native client; nothing changed" ;;
        5) echo "$4 needs a new entry: run the two fixture commands" ;;
        *) echo "no registration moved; nothing changed ($4 still runs another command: left as it is)" ;;
    esac
fi
if [ "$1" = update ] && [ "$2" = --native-capability ]; then echo "pseudolife-mcp native-update-v1"; fi
exit 0
'''

BASH = r'''
NATIVE_ARCHIVE="${NATIVE_ARCHIVE:-the verified fake archive}"
native_install() {
    printf 'native|install\n' >>"${CALL_LOG:-/dev/null}"
    [ "${FAKE_NATIVE_EXIT:-0}" = 0 ] || return 1
    native_fake_launcher="${FAKE_LAUNCHER:-$SHIM_PATH}"
    mkdir -p "$(dirname "$native_fake_launcher")"
    if [ -n "${FAKE_KEEP_LAUNCHER:-}" ] && [ -f "$native_fake_launcher" ]; then
        SHIM_PATH="$native_fake_launcher"
        return 0
    fi
    cat >"$native_fake_launcher" <<'NATIVE_STUB_LAUNCHER'
''' + LAUNCHER_SH + r'''NATIVE_STUB_LAUNCHER
    chmod 755 "$native_fake_launcher"
    SHIM_PATH="$native_fake_launcher"
    step "Native client fake installed at $SHIM_PATH"
}
native_installed_launcher() {
    native_fake_launcher="${FAKE_LAUNCHER:-}"
    if [ -n "$native_fake_launcher" ] && [ -f "$native_fake_launcher" ]; then printf '%s\n' "$native_fake_launcher"; fi
}
'''

# PowerShell: the launcher is a .cmd on Windows (an .exe cannot be a
# script) and a shell script elsewhere; calls go to $env:CALL_LOG.
POWERSHELL = r'''
$script:nativeArchive = "the verified fake archive"
$script:fakeLauncherSh = @'
''' + LAUNCHER_SH + r''''@
function Install-NativeClient {
    if ($env:CALL_LOG) { Add-Content -LiteralPath $env:CALL_LOG -Value 'native|install' }
    if ("$env:FAKE_NATIVE_EXIT" -and "$env:FAKE_NATIVE_EXIT" -ne "0") { return $null }
    $launcher = $env:FAKE_LAUNCHER
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $launcher) | Out-Null
    if ($env:FAKE_KEEP_LAUNCHER -and (Test-Path -LiteralPath $launcher -PathType Leaf)) { return $launcher }
    if ($IsWindows -or ($null -eq $IsWindows)) {
        $cmd = @(
            '@echo off',
            'if defined CALL_LOG echo launcher^|%*>>"%CALL_LOG%"',
            'if "%1 %2"=="installer migrate-registrations" (',
            '  if "%FAKE_MIGRATE_EXIT%"=="0" (echo moved %4 to the native client at %~f0 ^(each changed file has a private backup^)) else if "%FAKE_MIGRATE_EXIT%"=="4" (echo %4 already runs the native client; nothing changed) else if "%FAKE_MIGRATE_EXIT%"=="5" (echo %4 needs a new entry: run the two fixture commands) else (echo no registration moved; nothing changed)',
            ')',
            'if "%1 %2"=="update --native-capability" echo pseudolife-mcp native-update-v1',
            'exit /b 0'
        ) -join "`r`n"
        Set-Content -LiteralPath $launcher -Value $cmd -Encoding ascii
    } else {
        $script = if ($env:FAKE_LAUNCHER_SH) { $env:FAKE_LAUNCHER_SH } else { $script:fakeLauncherSh }
        Set-Content -LiteralPath $launcher -Value $script -NoNewline
        # No chmod lookup: some harnesses run with a PATH holding only their stubs.
        [System.IO.File]::SetUnixFileMode($launcher, [System.IO.UnixFileMode]"UserRead, UserWrite, UserExecute, GroupRead, GroupExecute, OtherRead, OtherExecute")
    }
    Step "Native client fake installed at $launcher"
    return $launcher
}
function Get-NativeInstalledLauncher {
    if ($env:FAKE_LAUNCHER -and (Test-Path -LiteralPath $env:FAKE_LAUNCHER -PathType Leaf)) { return $env:FAKE_LAUNCHER }
    return $null
}
'''


def powershell_env(launcher: str) -> dict[str, str]:
    """Environment the PowerShell stand-ins read; ``launcher`` should end in
    ``.cmd`` on Windows."""
    return {"FAKE_LAUNCHER": launcher, "FAKE_LAUNCHER_SH": LAUNCHER_SH}


# -- A fake release, for tests that run a whole installer ---------------------

RELEASE_TARGET = "x86_64-unknown-linux-gnu"

# Prepended to a test's own launcher body: what the installer's native block
# asks of the staged binary (its version, the runtime install, the native
# capability probe) is answered here, and everything else falls through.
RELEASE_PRELUDE = r'''#!/bin/sh
case "$1" in
    version) echo "pseudolife-mcp fake"; exit 0 ;;
    runtime)
        # The preflight's read-only tunnel-service check: nothing to refuse.
        if [ "$2" = install ] && [ "$3" = --check ]; then exit 0; fi
        if [ "${FAKE_NATIVE_EXIT:-0}" != 0 ]; then exit "$FAKE_NATIVE_EXIT"; fi
        mkdir -p "$(dirname "$PSEUDOLIFE_SHIM_LAUNCHER")"
        cp "$0" "$PSEUDOLIFE_SHIM_LAUNCHER"; chmod 755 "$PSEUDOLIFE_SHIM_LAUNCHER"
        echo "$PSEUDOLIFE_SHIM_LAUNCHER"; exit 0 ;;
esac
if [ "$1" = update ] && [ "$2" = --native-capability ]; then echo "pseudolife-mcp native-update-v1"; exit 0; fi
# The installers' probe of the staged release (ops/install-native.sh, NATIVE_INSTALLER_PROTOCOL).
if [ "$1" = installer ] && [ "$2" = --capability ]; then echo "pseudolife-mcp installer-protocol ${FAKE_INSTALLER_PROTOCOL:-%LEVEL%}"; exit 0; fi
'''.replace("%LEVEL%", str(LEVEL))


def write_release(directory, version: str, launcher_body: str) -> dict[str, str]:
    """A release directory holding the archive for ``RELEASE_TARGET`` (a
    shell script answering the native block, then ``launcher_body``) and its
    ``SHA256SUMS``. Returns the installer environment that selects it; the
    caller adds ``PSEUDOLIFE_SHIM_RUNTIMES`` / ``PSEUDOLIFE_SHIM_LAUNCHER``."""
    import hashlib
    import io
    import tarfile
    from pathlib import Path

    directory = Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    data = (RELEASE_PRELUDE + launcher_body).encode()
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        info = tarfile.TarInfo("pseudolife-mcp")
        info.size = len(data)
        info.mode = 0o755
        archive.addfile(info, io.BytesIO(data))
    name = f"pseudolife-mcp-{version}-{RELEASE_TARGET}.tar.gz"
    (directory / name).write_bytes(buffer.getvalue())
    digest = hashlib.sha256(buffer.getvalue()).hexdigest()
    (directory / "SHA256SUMS").write_text(f"{digest}  {name}\n", encoding="utf-8", newline="\n")
    return {"PSEUDOLIFE_NATIVE_ARCHIVE_URL": str(directory), "PSEUDOLIFE_NATIVE_TARGET": RELEASE_TARGET}


BASH += HELPER_SH
POWERSHELL += HELPER_PS


# -- A real native client, for tests that can run one -------------------------
# PSEUDOLIFE_NATIVE_TEST_BINARY names a debug pseudolife-stdio[.exe] built from
# the same commit; CI lanes that build one also set
# PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1, so a missing build fails instead
# of skipping.
def real_binary() -> Path | None:
    import os
    value = os.environ.get("PSEUDOLIFE_NATIVE_TEST_BINARY", "")
    path = Path(value) if value else None
    if path is not None and path.is_file():
        return path
    if os.environ.get("PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED") == "1":
        raise RuntimeError(
            "PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1, but PSEUDOLIFE_NATIVE_TEST_BINARY "
            f"({value or 'unset'}) names no file: build pseudolife-stdio first")
    return None


_ROOT = Path(__file__).resolve().parents[1].as_posix()


def native_cli(directory) -> Path:
    """A client for scripts that run ``"$PSEUDOLIFE_NATIVE_CLI" installer <step>``
    (ops/preflight-native.sh, ops/install-hook-native.sh): the real one when
    PSEUDOLIFE_NATIVE_TEST_BINARY names it, else a shell launcher in
    ``directory`` that answers each installer step with the stand-in. Neither
    looks Python up on PATH."""
    real = real_binary()
    if real is not None:
        return real
    directory = Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    launcher = directory / "pseudolife-mcp"
    launcher.write_text(
        "#!/bin/sh\n"
        '[ "$1" = installer ] || { echo "stub client: only installer steps" >&2; exit 2; }\n'
        "shift\n"
        f'{_BINARY_SH}exec "{_PYTHON}" "{_STANDIN}" "{_ROOT}" "$@"\n',
        encoding="utf-8", newline="\n")
    launcher.chmod(0o755)
    return launcher


def host_target() -> str | None:
    """This machine's release target triple, or None for one no release has."""
    import platform
    machine = platform.machine().lower()
    arm = machine in ("arm64", "aarch64")
    if sys.platform == "win32":
        return None if arm else "x86_64-pc-windows-msvc"
    if sys.platform == "darwin":
        return "aarch64-apple-darwin" if arm else "x86_64-apple-darwin"
    if sys.platform.startswith("linux"):
        return "aarch64-unknown-linux-gnu" if arm else "x86_64-unknown-linux-gnu"
    return None


def archive_binary_limit() -> int:
    """``runtime install``'s limit on the one binary in a release archive
    (``BINARY_LIMIT`` in ``rust/shim/src/runtime/install.rs``), read from the
    source so a test never packs to a stale number."""
    import re
    source = (Path(__file__).resolve().parents[1] / "rust/shim/src/runtime/install.rs").read_text(encoding="utf-8")
    match = re.search(r"const BINARY_LIMIT: u64 = ([0-9 *]+);", source)
    assert match, "BINARY_LIMIT is no longer a product of integers in rust/shim/src/runtime/install.rs"
    limit = 1
    for factor in match.group(1).split("*"):
        limit *= int(factor)
    return limit


def release_copy(binary: Path, folder: Path) -> Path:
    """The built client as a release archive carries it: a copy in ``folder``
    (the test's own temp folder; the built binary is never touched).

    On Linux a debug build embeds its debug info (about 300 MB on the hosted
    ``test`` lane), past ``archive_binary_limit()``, so the copy is stripped of
    it with ``strip --strip-debug``, as a release binary ships. A macOS debug
    build leaves its debug info in the object files and a Windows one in a
    .pdb, so there the copy is the binary as built and no tool is needed."""
    import os
    import shutil
    import subprocess

    import pytest

    folder.mkdir(parents=True, exist_ok=True)
    copy = folder / binary.name
    shutil.copyfile(binary, copy)
    copy.chmod(0o755)
    if sys.platform.startswith("linux"):
        strip = shutil.which("strip")
        if strip is None:
            reason = ("strip (binutils) is needed to pack the debug-built native client the way a release "
                      "ships it; install binutils")
            if os.environ.get("PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED") == "1":
                pytest.fail(reason + " (PSEUDOLIFE_NATIVE_TEST_BINARY_REQUIRED=1, so this is not skipped)")
            pytest.skip(reason)
        stripped = subprocess.run([strip, "--strip-debug", str(copy)], capture_output=True, text=True,
                                  timeout=300, check=False)
        if stripped.returncode != 0:
            pytest.fail(f"{strip} --strip-debug {copy} exited {stripped.returncode}: "
                        f"{(stripped.stderr or stripped.stdout).strip()}")
    size, limit = copy.stat().st_size, archive_binary_limit()
    assert size <= limit, (
        f"the native client packed for this test is {size} bytes (built: {binary.stat().st_size} bytes), "
        f"past runtime install's {limit}-byte limit on a release binary (BINARY_LIMIT in "
        "rust/shim/src/runtime/install.rs), so its install would be refused")
    return copy

# Harnesses whose fake shim sits in $FIXTURE_SHIM_BIN (test_codex_hooks.py).
NATIVE_FROM_SHIM_BIN_SH = 'FAKE_LAUNCHER="$FIXTURE_SHIM_BIN/pseudolife-mcp"\nFAKE_KEEP_LAUNCHER=1\n' + BASH
NATIVE_UNAVAILABLE_SH = (
    'NATIVE_ARCHIVE="the verified fake archive"\n'
    "native_install() { return 1; }\n"
    "native_installed_launcher() { :; }\n" + HELPER_SH)
NATIVE_FROM_SHIM_BIN_PS = (
    # The fixture's shim-bin holds both names; its tests expect the .exe one
    # on every platform, as the earlier pipx lookup found it first.
    "$env:FAKE_LAUNCHER = Join-Path $env:FIXTURE_SHIM_BIN 'pseudolife-mcp.exe'\n"
    "$env:FAKE_KEEP_LAUNCHER = '1'\n" + POWERSHELL)
