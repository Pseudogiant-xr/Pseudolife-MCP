"""The recorded answers of the installer steps, and the sliced tests' stand-in.

``tests/fixtures/installer_native_goldens.json`` records what each
``pseudolife-mcp installer <step>`` case prints, exits with and leaves on disk
(recorded from the Python helpers those steps replaced, which are gone).
``rust/shim/tests/cli_installer_goldens.rs`` replays every case against the
native steps. The sliced installer tests run ``tests/native_helper_standin.py``
in place of the native client: it sends the native steps (``NATIVE_STEPS``) to
a built native client and answers the rest itself, so this test holds its own
answers to the same record. A change that moves an answer on purpose updates
the record in the same change (committed goldens are Rust regression
snapshots).
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import pytest

from tests.native_helper_standin import NATIVE_STEPS

ROOT = Path(__file__).resolve().parents[1]
GOLDENS = ROOT / "tests" / "fixtures" / "installer_native_goldens.json"
STANDIN = ROOT / "tests" / "native_helper_standin.py"


def _cases():
    return json.loads(GOLDENS.read_text(encoding="utf-8"))["cases"]


def _standin_cases():
    """The cases whose every step the stand-in answers itself; the native
    steps' cases are cli_installer_goldens.rs's alone."""
    return [case for case in _cases() if not any(step["argv"][0] in NATIVE_STEPS for step in case["steps"])]


def _home_forms(home: str) -> list[str]:
    """The spellings of the home path an output can carry, longest first."""
    forms = {home, home.replace("\\", "/"), json.dumps(home)[1:-1]}
    return sorted(forms, key=len, reverse=True)


# client_config._backup's stamp: the time a backup was taken.
STAMP = re.compile(r"\.bak-pseudolife-\d{8}-\d{6}-\d{6}")
# install-hook's backup stamp (local time, with a counter for a repeat).
HOOK_STAMP = re.compile(r"\.bak-\d{8}-\d{6}(-\d+)?")


def placeholder(text: str, home: str, paths: bool) -> str:
    for form in _home_forms(home):
        text = text.replace(form, "{HOME}")
    text = STAMP.sub(".bak-pseudolife-<stamp>", text)
    text = HOOK_STAMP.sub(".bak-<stamp>", text)
    if paths:
        # A path printed after the home uses the host's separator.
        text = text.replace("\\\\", "/").replace("\\", "/")
    return text


def expand(value: str, home: str) -> str:
    return value.replace("{HOME}", home)


def _environment(home: Path, extra: dict[str, str]) -> dict[str, str]:
    env = {key: os.environ[key] for key in ("SystemRoot", "SYSTEMROOT", "WINDIR", "TEMP", "TMP") if key in os.environ}
    (home / "empty-path").mkdir(exist_ok=True)
    env.update(HOME=str(home), USERPROFILE=str(home), LOCALAPPDATA=str(home / "Local"),
               APPDATA=str(home / "Roaming"), PATH=str(home / "empty-path"),
               PSEUDOLIFE_MCP_DAEMON_URL="http://127.0.0.1:1", PYTHONIOENCODING="utf-8",
               PYTHONDONTWRITEBYTECODE="1")
    env.update({key: expand(value, str(home)) for key, value in extra.items()})
    return env


def run_case(case: dict) -> dict:
    """The case run against the stand-in: each step's exit, stdout and
    stderr, and the files it names afterwards, placeholdered."""
    # Resolved, because mkdtemp() is not: the helpers make a relative path
    # absolute against getcwd(), which reports the physical path, and refuse
    # a credential path with a symlinked ancestor. macOS's mkdtemp() is under
    # /var, a symlink to /private/var; so is any TMPDIR reached by a symlink.
    home = Path(tempfile.mkdtemp(prefix="installer-goldens-")).resolve()
    try:
        if os.name != "nt":
            home.chmod(0o700)
        for name, text in case.get("files", {}).items():
            target = home / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(expand(text, str(home)).encode("utf-8"))
        paths = bool(case.get("paths"))
        steps = []
        for step in case["steps"]:
            argv = [expand(arg, str(home)) for arg in step["argv"]]
            stdin = step.get("stdin")
            result = subprocess.run(
                [sys.executable, "-I", str(STANDIN), str(ROOT), *argv], cwd=home,
                env=_environment(home, case.get("env", {})),
                input=None if stdin is None else expand(stdin, str(home)).encode("utf-8"),
                stdin=subprocess.DEVNULL if stdin is None else None,
                capture_output=True, timeout=120, check=False)
            steps.append({
                "argv": step["argv"],
                "stdin": stdin,
                "exit": result.returncode,
                "stdout": placeholder(result.stdout.decode("utf-8", "replace").replace("\r\n", "\n"), str(home), paths),
                # A case may leave stderr out: the Python helpers' logging
                # warnings (its token-map parser's) are not part of the
                # contract, and the native steps do not print them.
                "stderr": (placeholder(result.stderr.decode("utf-8", "replace").replace("\r\n", "\n"), str(home), paths)
                           if case.get("compare_stderr", True) else None),
            })
        after = {}
        for name in case.get("files_after", {}):
            target = home / name
            # Compared as text: Python's write_text writes CRLF on Windows
            # where the native steps write LF, and every reader of these
            # files reads either.
            after[name] = (placeholder(target.read_bytes().decode("utf-8", "replace").replace("\r\n", "\n"),
                                       str(home), paths)
                           if target.is_file() else None)
        return {"steps": steps, "files_after": after}
    finally:
        shutil.rmtree(home, ignore_errors=True)


@pytest.mark.parametrize("case", _standin_cases(), ids=lambda case: case["name"])
def test_the_stand_in_matches_the_recorded_answer(case):
    observed = run_case(case)
    assert observed["steps"] == case["steps"]
    if "files_after" in case:
        assert observed["files_after"] == case["files_after"]


def test_the_stand_in_answers_some_cases_and_the_native_client_the_rest():
    # A case the stand-in cannot answer belongs to the native steps (each
    # step of it, so a mixed case is never replayed half here).
    standin = _standin_cases()
    assert standin and len(standin) < len(_cases())
    for case in _cases():
        native = [step["argv"][0] in NATIVE_STEPS for step in case["steps"]]
        assert all(native) or not any(native), case["name"]


def test_every_case_is_recorded():
    for case in _cases():
        assert case["steps"], case["name"]
        assert all("exit" in step and "stdout" in step for step in case["steps"]), case["name"]
