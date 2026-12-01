"""The checkout wrappers run the native update, without Docker, a bank or an installed package.

``ops/update.sh`` and ``ops/update.ps1`` always run the installed native
client's ``pseudolife-mcp update --checkout <checkout>`` once it answers the
checkout-deploy capability line. The Python updater is retired (maintainer
ruling, 1 December 2026): a Python on PATH is never asked, and without a
native client that answers, the wrappers refuse (exit 1), naming the
installer, before anything changes.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

ROOT = Path(__file__).resolve().parents[2]
NATIVE_CAPABILITY = "pseudolife-mcp native-update-v1"
# Deadline for one `pwsh -File ops/update.ps1` spawn (issue #1299). The
# missing-argument refusal (`-Tag` with no value) timed out at the old flat
# 30 s twice on hosted windows-latest (runs 41955075994 and 42348225338), while
# every other pwsh case there stayed under 2.8 s and 20 Windows dev VM runs
# passed. Its error path walks PowerShell's module path. Measured 2026-11-07 on
# the maintainer's Windows host (pwsh 7.6, idle): 0.59-0.62 s with the
# inherited module path, 0.36-0.42 s with an empty one (the unknown-flag
# refusal takes about 0.4 s). A hosted runner installs far more modules, so the
# fixture pins PSModulePath (`fixture`). 60 s is still about 150x the pinned
# time; bash spawns keep 30 s.
PWSH_SPAWN_SECONDS = 60


def fixture(tmp_path, code):
    repo = tmp_path / "checkout"
    (repo / "ops").mkdir(parents=True)
    for name in ("update.sh", "update.ps1"):
        shutil.copyfile(ROOT / "ops" / name, repo / "ops" / name)
    driver = tmp_path / "native.py"
    output = tmp_path / "arguments.json"
    driver.write_text("import json,sys,pathlib\n"
                      f"if sys.argv[1:] == ['update', '--native-capability']:\n"
                      f"    print({NATIVE_CAPABILITY!r}); raise SystemExit(0)\n"
                      f"pathlib.Path({str(output)!r}).write_text(json.dumps(sys.argv[1:]))\n"
                      f"raise SystemExit({code})\n", encoding="utf-8")
    native = tmp_path / ("native.cmd" if os.name == "nt" else "native")
    if os.name == "nt":
        native.write_text(f'@echo off\r\n"{sys.executable}" "{driver}" %*\r\nexit /b %errorlevel%\r\n')
    else:
        import shlex
        native.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(driver))} \"$@\"\n")
        native.chmod(0o755)
    # Deliberately no inherited connection, credential or client configuration.
    env = {key: os.environ[key] for key in ("SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "PATH") if key in os.environ}
    temporary = tmp_path / "tmp"
    temporary.mkdir()
    # An empty module path: pwsh's error paths then never scan the runner's
    # installed modules (issue #1299, PWSH_SPAWN_SECONDS); its own $PSHOME
    # modules still load.
    modules = tmp_path / "psmodules"
    modules.mkdir()
    env["PSModulePath"] = str(modules)
    env.update(HOME=str(tmp_path / "home"), USERPROFILE=str(tmp_path / "home"),
               TEMP=str(temporary), TMP=str(temporary), TMPDIR=temporary.as_posix(),
               PSEUDOLIFE_NATIVE_CLI=str(native))
    return repo, env, output


@pytest.mark.parametrize("code", [0, 1, 2, 3, 4, 5, 7])
@pytest.mark.parametrize("shell", ["pwsh", "bash"])
def test_the_native_update_gets_the_flags_and_its_exit_is_the_wrappers(tmp_path, code, shell):
    if shell == "bash" and os.name == "nt":
        program = next((str(path) for path in (Path(os.environ.get("PROGRAMFILES", "C:/Program Files")) / "Git/bin/bash.exe",
                                               Path(os.environ.get("LOCALAPPDATA", "")) / "Programs/Git/bin/bash.exe") if path.is_file()), None)
    else:
        program = shutil.which(shell)
    if not program:
        pytest.skip(f"{shell} unavailable")
    repo, env, output = fixture(tmp_path, code)
    if shell == "bash" and os.name == "nt":
        import shlex
        native = tmp_path / "native-bash"
        native.write_text("#!/bin/sh\nexec " + shlex.quote(sys.executable.replace("\\", "/"))
                          + " " + shlex.quote(str(tmp_path / "native.py").replace("\\", "/")) + ' "$@"\n')
        native.chmod(0o755)
        env["PSEUDOLIFE_NATIVE_CLI"] = str(native).replace("\\", "/")
    if shell == "pwsh":
        argv = [program, "-NoProfile", "-NonInteractive", "-File", str(repo / "ops/update.ps1"),
                "-Engine", "rust", "-Shadow", "-Tag", "pre-fixture", "-NoTestLogin"]
    else:
        argv = [program, str(repo / "ops/update.sh").replace("\\", "/"), "--engine", "rust", "--shadow", "--tag", "pre-fixture", "--no-test-login"]
    result = subprocess.run(argv, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                            timeout=PWSH_SPAWN_SECONDS if shell == "pwsh" else 30)
    assert result.returncode == code, result.stderr.decode(errors="replace")
    args = json.loads(output.read_text())
    assert args[:3] == ["update", "--checkout", str(repo)] or (
        shell == "bash" and args[:2] == ["update", "--checkout"] and Path(args[2]).name == "checkout")
    assert args[args.index("--engine") + 1] == "rust"
    assert args[args.index("--rollback-tag") + 1] == "pre-fixture"
    assert "--shadow" in args and "--no-test-login" in args


def test_the_python_updater_is_gone():
    assert not (ROOT / "ops" / "update.py").exists()
    for name in ("update.sh", "update.ps1"):
        text = (ROOT / "ops" / name).read_text(encoding="utf-8")
        assert "update.py" not in text and "python_cmd" not in text and "Python >= 3.10" not in text, name


def _shell_program(shell):
    if shell == "bash" and os.name == "nt":
        paths = (Path(os.environ.get("PROGRAMFILES", "C:/Program Files")) / "Git/bin/bash.exe",
                 Path(os.environ.get("LOCALAPPDATA", "")) / "Programs/Git/bin/bash.exe")
        return next((str(path) for path in paths if path.is_file()), None)
    return shutil.which(shell)


@pytest.mark.parametrize("probe", ["stdin", "prompt"])
def test_powershell_fixture_cannot_consume_parent_input(tmp_path, probe):
    if not _shell_program("pwsh"):
        pytest.skip("pwsh unavailable")
    scripts = {
        "stdin": "if ($null -ne [Console]::In.ReadLine()) { throw 'inherited caller input' }\n"
                 "Write-Output 'stdin EOF'\n",
        "prompt": "try { $null = Read-Host 'Unexpected fixture prompt' }\n"
                  "catch { Write-Output 'prompt refused'; exit 0 }\n"
                  "throw 'accepted an interactive prompt'\n",
    }
    worker = tmp_path / "invoke.py"
    worker.write_text(
        "import pathlib, runpy, sys\n"
        f"module = runpy.run_path({str(Path(__file__).resolve())!r})\n"
        "wrapper = module['Wrapper'](pathlib.Path(sys.argv[1]), 'pwsh')\n"
        f"(wrapper.repo / 'ops/update.ps1').write_text({scripts[probe]!r}, encoding='utf-8')\n"
        "result = wrapper.run()\n"
        "print(result.stdout, end='')\n"
        "print(result.stderr, end='', file=sys.stderr)\n"
        "raise SystemExit(result.returncode)\n", encoding="utf-8")
    _, env, _ = fixture(tmp_path / "parent", 0)
    output = tmp_path / "worker.log"
    with output.open("w", encoding="utf-8") as log:
        child = subprocess.Popen([sys.executable, str(worker), str(tmp_path / "child")],
                                 env=env, stdin=subprocess.PIPE, stdout=log, stderr=log)
        try:
            # Keep the parent's pipe open: neither EOF nor pytest's stdin capture
            # should make an accidentally interactive child appear isolated.
            child.stdin.write(b"input belonging to the parent\n")
            child.stdin.flush()
            # The worker's own pwsh spawn may take PWSH_SPAWN_SECONDS; wait past it.
            child.wait(timeout=PWSH_SPAWN_SECONDS + 30)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            child.stdin.close()
    text = output.read_text(encoding="utf-8")
    assert child.returncode == 0, text
    assert text.strip() == {"stdin": "stdin EOF", "prompt": "prompt refused"}[probe]


class Wrapper:
    """A closed PATH with a driver standing in for the native client, and
    Python stand-ins that record being asked."""

    def __init__(self, tmp_path, shell):
        self.shell = shell
        self.program = _shell_program(shell)
        if not self.program:
            pytest.skip(f"{shell} unavailable")
        self.root = tmp_path
        self.repo, self.env, self.native_args = fixture(tmp_path, 7)
        self.env.update(LOCALAPPDATA=str(tmp_path / "local data"),
                        XDG_DATA_HOME=str(tmp_path / "local data"))
        self.bin = tmp_path / "path with spaces"
        self.bin.mkdir()
        self.env["PATH"] = str(self.bin)
        self.python_probes = tmp_path / "python-probes.json"
        self.native_probes = tmp_path / "native-probes.json"
        driver = tmp_path / "native-capability.py"
        driver.write_text(
            "import json, os, pathlib, sys\n"
            "if sys.argv[1:] == ['update', '--native-capability']:\n"
            f"    pathlib.Path({str(self.native_probes)!r}).write_text('probed')\n"
            "    if os.environ.get('FIXTURE_DEFERRED'): raise SystemExit(1)\n"
            f"    print(os.environ.get('FIXTURE_HELP', {NATIVE_CAPABILITY!r}))\n"
            "    raise SystemExit(int(os.environ.get('FIXTURE_HELP_EXIT', '0')))\n"
            f"pathlib.Path({str(self.native_args)!r}).write_text(json.dumps(sys.argv[1:]))\n"
            "raise SystemExit(7)\n", encoding="utf-8")
        self.native = self._driver(self.bin / "native", driver)
        self.env["PSEUDOLIFE_NATIVE_CLI"] = str(self.native)
        if shell == "bash":
            import shlex
            # Keep discovery deterministic without removing shell utilities.
            for name in ("dirname", "grep", "cp", "tr", "date", "basename"):
                executable = (Path(self.program).parents[1] / "usr/bin" / f"{name}.exe"
                              if os.name == "nt" else Path(shutil.which(name)))
                path = self.bin / name
                path.write_text("#!/bin/sh\nexec " + shlex.quote(str(executable).replace("\\", "/"))
                                + ' "$@"\n', encoding="utf-8", newline="\n")
                path.chmod(0o755)

    def _driver(self, path, driver):
        if self.shell == "pwsh" and os.name == "nt":
            path = path.with_suffix(".cmd")
            path.write_text(f'@echo off\r\n"{sys.executable}" "{driver}" %*\r\nexit /b %errorlevel%\r\n',
                            encoding="utf-8", newline="")
        else:
            import shlex
            path.write_text("#!/bin/sh\nexec " + shlex.quote(sys.executable.replace("\\", "/"))
                            + " " + shlex.quote(str(driver).replace("\\", "/")) + ' "$@"\n',
                            encoding="utf-8", newline="\n")
            path.chmod(0o755)
        return path

    def python(self):
        """A usable Python on PATH, as the wrappers once looked for: each name
        records being asked anything."""
        driver = self.root / "python-oracle.py"
        driver.write_text("import pathlib\n"
                          f"pathlib.Path({str(self.python_probes)!r}).write_text('asked')\n", encoding="utf-8")
        for name in ("python", "python3", "py"):
            self._driver(self.bin / name, driver)

    def run(self, *args):
        argv = ([self.program, "-NoProfile", "-NonInteractive", "-File", str(self.repo / "ops/update.ps1")]
                if self.shell == "pwsh" else
                [self.program, "--noprofile", "--norc", str(self.repo / "ops/update.sh").replace("\\", "/")])
        # These fixtures never ask for input; a runner's open stdin must not
        # turn an accidental read or PowerShell prompt into a stalled test.
        return subprocess.run([*argv, *args], env=self.env, stdin=subprocess.DEVNULL, capture_output=True,
                              text=True, timeout=PWSH_SPAWN_SECONDS if self.shell == "pwsh" else 30)

    def crlf(self):
        path = self.repo / "ops/.env"
        path.write_bytes(b"FIXTURE_VALUE=unchanged\r\n")
        return path, path.stat().st_mtime_ns

    def unchanged(self, path, mtime):
        assert path.read_bytes() == b"FIXTURE_VALUE=unchanged\r\n"
        assert path.stat().st_mtime_ns == mtime
        assert not list(path.parent.glob(".env.crlf-*"))


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("selection", [None, "flag", "env", "env-off"])
def test_a_usable_python_is_never_asked_and_native_runs(tmp_path, shell, selection):
    # --native / -Native and PSEUDOLIFE_NATIVE_UPDATE once chose the native
    # updater; it is now the only one, and they change nothing.
    wrapper = Wrapper(tmp_path, shell)
    wrapper.python()
    args = []
    if selection == "flag":
        args = ["--native" if shell == "bash" else "-Native"]
    elif selection == "env":
        wrapper.env["PSEUDOLIFE_NATIVE_UPDATE"] = "1"
    elif selection == "env-off":
        wrapper.env["PSEUDOLIFE_NATIVE_UPDATE"] = "0"
    result = wrapper.run(*args)
    assert result.returncode == 7, result.stderr
    assert json.loads(wrapper.native_args.read_text())[:2] == ["update", "--checkout"]
    assert wrapper.native_probes.exists(), "the capability line is asked first"
    assert not wrapper.python_probes.exists()
    assert result.stderr == "" and result.stdout == ""


def test_powershell_never_imports_a_module_to_find_python(tmp_path):
    wrapper = Wrapper(tmp_path, "pwsh")
    modules = tmp_path / "modules"
    module = modules / "FixturePython"
    module.mkdir(parents=True)
    loaded = tmp_path / "module-loaded"
    literal = str(loaded).replace("'", "''")
    (module / "FixturePython.psd1").write_text(
        "@{ ModuleVersion='1.0'; RootModule='FixturePython.psm1'; FunctionsToExport=@('python') }",
        encoding="utf-8")
    (module / "FixturePython.psm1").write_text(
        f"[IO.File]::WriteAllText('{literal}', 'loaded')\n"
        "function python { $global:LASTEXITCODE = 0 }\n", encoding="utf-8")
    wrapper.env["PSModulePath"] = str(modules)
    result = wrapper.run()
    assert not loaded.exists(), "the wrapper imported an unrelated PowerShell module"
    assert result.returncode == 7, result.stderr
    assert wrapper.native_args.exists()


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("resolution", ["cli", "shim", "stable"])
def test_the_native_client_is_found_where_it_is_installed(tmp_path, shell, resolution):
    if resolution == "stable" and shell == "pwsh" and os.name == "nt":
        pytest.skip("stable .exe execution requires a real installed-native integration fixture")
    wrapper = Wrapper(tmp_path, shell)
    if resolution != "cli":
        wrapper.env.pop("PSEUDOLIFE_NATIVE_CLI")
    if resolution == "shim":
        wrapper.env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(wrapper.native)
    elif resolution == "stable":
        # Where the installer on this OS puts it, whichever shell runs the
        # wrapper (Git Bash on Windows looks for the Windows launcher).
        suffix = ".exe" if os.name == "nt" else ""
        stable = Path(wrapper.env["LOCALAPPDATA"]) / "pseudolife-mcp/bin" / f"pseudolife-mcp{suffix}"
        stable.parent.mkdir(parents=True)
        shutil.copyfile(wrapper.native, stable)
        stable.chmod(0o755)
    result = wrapper.run()
    assert result.returncode == 7, result.stderr
    assert wrapper.native_probes.exists()
    assert result.stderr == "" and result.stdout == ""


def _installer(shell):
    return "ops/install.sh" if shell == "bash" else "ops\\install.ps1"


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("invalid", ["missing", "directory", "generic-help", "near-help", "extra-help", "failed-help",
                                     "deferred-update"])
def test_without_a_native_client_that_runs_checkout_deploys_it_refuses_naming_the_installer(tmp_path, shell, invalid):
    wrapper = Wrapper(tmp_path, shell)
    wrapper.python()
    path, mtime = wrapper.crlf()
    if invalid == "missing":
        wrapper.env["PSEUDOLIFE_NATIVE_CLI"] = str(tmp_path / "absent")
    elif invalid == "directory":
        wrapper.env["PSEUDOLIFE_NATIVE_CLI"] = str(tmp_path)
    elif invalid == "generic-help":
        wrapper.env["FIXTURE_HELP"] = "usage: pseudolife-mcp [shim|update]"
    elif invalid == "near-help":
        wrapper.env["FIXTURE_HELP"] = "prefix " + NATIVE_CAPABILITY
    elif invalid == "extra-help":
        wrapper.env["FIXTURE_HELP"] = NATIVE_CAPABILITY + "\nextra output"
    elif invalid == "deferred-update":
        wrapper.env["FIXTURE_DEFERRED"] = "1"
    else:
        wrapper.env["FIXTURE_HELP_EXIT"] = "7"
    result = wrapper.run()
    assert result.returncode == 1, result.stderr
    [line] = result.stderr.splitlines()
    cli = wrapper.env["PSEUDOLIFE_NATIVE_CLI"]
    if invalid in ("missing", "directory"):
        assert line == (f"The native pseudolife-mcp client, which runs checkout deploys, is not installed at {cli}: "
                        f"run {_installer(shell)}, or set PSEUDOLIFE_NATIVE_CLI to it. Nothing was changed."), line
    else:
        assert line == (f"The native pseudolife-mcp client at {cli} does not run checkout deploys (it does not answer "
                        f"update --native-capability with {NATIVE_CAPABILITY}): rerun {_installer(shell)} to update "
                        "it, or set PSEUDOLIFE_NATIVE_CLI to one that does. Nothing was changed."), line
    assert "Python" not in line
    assert not wrapper.native_args.exists() and not wrapper.python_probes.exists()
    wrapper.unchanged(path, mtime)


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
@pytest.mark.parametrize("refusal", ["flag", "missing-value", "clients-only", "native-missing", "native-directory"])
def test_wrapper_refusals_precede_crlf_normalization(tmp_path, shell, refusal):
    wrapper = Wrapper(tmp_path, shell)
    wrapper.python()
    path, mtime = wrapper.crlf()
    if refusal.startswith("native-"):
        wrapper.env["PSEUDOLIFE_NATIVE_CLI"] = str(tmp_path if refusal == "native-directory" else tmp_path / "absent")
        args = []
    elif refusal == "clients-only":
        args = ["--clients-only" if shell == "bash" else "-ClientsOnly"]
    elif refusal == "missing-value":
        args = ["--tag" if shell == "bash" else "-Tag"]
    else:
        args = ["--bogus" if shell == "bash" else "-Bogus"]
    result = wrapper.run(*args)
    assert result.returncode != 0, result.stderr
    assert not wrapper.native_args.exists() and not wrapper.python_probes.exists()
    assert not wrapper.native_probes.exists()
    wrapper.unchanged(path, mtime)


def test_powershell_refuses_an_unknown_parameter_before_anything_runs(tmp_path):
    wrapper = Wrapper(tmp_path, "pwsh")
    wrapper.python()
    result = wrapper.run("-Bogus")
    assert result.returncode == 2, result.stderr
    assert "unknown update argument" in result.stderr
    assert not wrapper.native_args.exists() and not wrapper.native_probes.exists()
    assert not wrapper.python_probes.exists()


@pytest.mark.skipif(os.name == "nt", reason="POSIX executable permission contract")
@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_nonexecutable_native_refuses_without_env_mutation(tmp_path, shell):
    wrapper = Wrapper(tmp_path, shell)
    wrapper.native.chmod(0o600)
    path, mtime = wrapper.crlf()
    result = wrapper.run()
    assert result.returncode == 1, result.stderr
    assert "Nothing was changed." in result.stderr
    assert not wrapper.native_args.exists()
    wrapper.unchanged(path, mtime)


@pytest.mark.parametrize("shell", ["bash", "pwsh"])
def test_invalid_explicit_cli_path_does_not_fall_through_to_shim(tmp_path, shell):
    wrapper = Wrapper(tmp_path, shell)
    wrapper.env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(wrapper.native)
    wrapper.env["PSEUDOLIFE_NATIVE_CLI"] = str(tmp_path / "missing-cli")
    path, mtime = wrapper.crlf()
    result = wrapper.run()
    assert result.returncode == 1, result.stderr
    assert not wrapper.native_args.exists() and not wrapper.native_probes.exists()
    wrapper.unchanged(path, mtime)


@pytest.mark.skipif(os.name == "nt", reason="Git Bash reads CRLF files as LF in MSYS text mode")
def test_bash_update_still_normalizes_crlf_env(tmp_path):
    wrapper = Wrapper(tmp_path, "bash")
    path, _ = wrapper.crlf()
    result = wrapper.run()
    assert result.returncode == 7, result.stderr
    assert path.read_bytes() == b"FIXTURE_VALUE=unchanged\n"
    [backup] = list(path.parent.glob(".env.crlf-*"))
    assert backup.read_bytes() == b"FIXTURE_VALUE=unchanged\r\n"


def test_capability_probe_requires_implemented_native_update(tmp_path):
    binary = os.environ.get("PSEUDOLIFE_UPDATE_TEST_BINARY") or os.environ.get("PSEUDOLIFE_RUST_BINARY")
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    result = subprocess.run([str(Path(binary).resolve()), "update", "--native-capability"],
                            env={k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR") if k in os.environ},
                            cwd=tmp_path, capture_output=True, text=True, timeout=10)
    assert result.returncode == 0, result.stderr
    assert result.stdout == NATIVE_CAPABILITY + "\n" and result.stderr == ""
    assert not list(tmp_path.iterdir())


@pytest.mark.skipif(os.name != "nt", reason="Windows installed .exe contract")
def test_windows_wrapper_finds_the_installed_native_runtime(tmp_path):
    import hashlib
    import zipfile

    binary = os.environ.get("PSEUDOLIFE_UPDATE_TEST_BINARY") or os.environ.get("PSEUDOLIFE_RUST_BINARY")
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    binary = str(Path(binary).resolve())
    wrapper = Wrapper(tmp_path, "pwsh")
    wrapper.env.pop("PSEUDOLIFE_NATIVE_CLI")
    wrapper.env["PSEUDOLIFE_MCP_DATA_DIR"] = str(tmp_path / "update-data")
    # Native validation stops at this deliberately incomplete checkout, before
    # any Docker operation, download, bank access or client movement.
    wrapper.python()
    archive = tmp_path / "pseudolife-mcp-1.2.3-x86_64-pc-windows-msvc.zip"
    with zipfile.ZipFile(archive, "w") as bundle:
        bundle.write(binary, "pseudolife-mcp.exe")
    sums = tmp_path / "SHA256SUMS"
    sums.write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n", encoding="ascii")
    install = subprocess.run([binary, "runtime", "install", "--archive", str(archive),
                              "--sha256sums", str(sums), "--version", "1.2.3", "--json"],
                             env=wrapper.env, capture_output=True, text=True, timeout=60)
    assert install.returncode == 0, install.stdout + install.stderr
    assert json.loads(install.stdout)["state"] == "installed"
    result = wrapper.run()
    assert result.returncode == 2, result.stdout + result.stderr
    assert "--checkout must name a Pseudolife-MCP checkout" in result.stderr
    assert not wrapper.python_probes.exists()
