"""The session's project name the session-start hooks send (issue #1515).

Both session-start hooks (``session-start.sh`` under bash, Git Bash on
Windows; ``lifecycle.ps1`` under PowerShell 7) send the session's project by
name only, so the daemon can show the lessons that fit it: in a repository,
the origin remote's repository name when the origin is a remote URL (a
scheme URL other than ``file://``, or scp-form ``host:path``), else the main
checkout's folder (a linked worktree gives its main checkout's); outside
one, the folder's own name. Never a path, and nothing from the home folder
or a filesystem root, nor for a repository rooted at either, whatever its
origin (dotfiles at home are the user's own). The
native client's ``briefing`` follows the same rule
(``rust/shim/src/cli/project_name.rs``).

These run on every platform: the Windows lane runs both hooks natively,
macOS runs them under its bash 3.2.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest

from tests.hook_helpers import (HOOK_PROCESS_TIMEOUT, ROOT, bash_exe, isolated_env,
                                recording_daemon)

HOOKS = ROOT / "plugin" / "hooks"
START = json.dumps({"session_id": "sess-1", "source": "startup",
                    "hook_event_name": "SessionStart"})


@pytest.fixture
def daemon():
    server, worker, paths = recording_daemon()
    yield server, paths
    server.shutdown()
    server.server_close()
    worker.join(timeout=2)


def _env(tmp_path, server):
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    env = isolated_env(tmp_path / "codex-home")
    env = {k: v for k, v in env.items()
           if not k.startswith(("PSEUDOLIFE_", "CLAUDE_")) and k != "PLUGIN_ROOT"}
    env.update({"PSEUDOLIFE_MCP_DAEMON_URL": f"http://127.0.0.1:{server.server_port}",
                "PSEUDOLIFE_MCP_TOKEN": "fixture-token",
                "PSEUDOLIFE_DIGEST_DIR": str(tmp_path / "digests"),
                "PSEUDOLIFE_SHIM_LAUNCHER": str(tmp_path / "absent-launcher"),
                "XDG_DATA_HOME": str(tmp_path / "xdg"),
                # bash reads HOME; PowerShell's $HOME is USERPROFILE on Windows.
                "HOME": str(home), "USERPROFILE": str(home)})
    return env


def _git(*args, cwd):
    env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}
    subprocess.run(["git", *args], cwd=cwd, env=env, check=True, capture_output=True,
                   timeout=60)


def _checkout(path, origin=None):
    path.mkdir(parents=True, exist_ok=True)
    _git("-c", "init.defaultBranch=main", "init", "-q", cwd=path)
    if origin:
        _git("remote", "add", "origin", origin, cwd=path)
    return path


def _bash_start(cwd, env):
    subprocess.run([bash_exe(), str(HOOKS / "session-start.sh")], input=START, env=env,
                   cwd=cwd, capture_output=True, text=True, timeout=HOOK_PROCESS_TIMEOUT,
                   check=True)


def _pwsh_start(cwd, env):
    import shutil
    pwsh = shutil.which("pwsh")
    if not pwsh:
        pytest.skip("PowerShell 7 is not installed")
    subprocess.run([pwsh, "-NoProfile", "-File", str(HOOKS / "lifecycle.ps1"),
                    "-Event", "SessionStart"], input=START, env=env, cwd=cwd,
                   capture_output=True, text=True, timeout=HOOK_PROCESS_TIMEOUT, check=True)


HOOK_RUNNERS = [pytest.param(_bash_start, id="session-start.sh"),
                pytest.param(_pwsh_start, id="lifecycle.ps1")]


def _sent_query(daemon, run, cwd, env):
    _, paths = daemon
    run(cwd, env)
    starts = [urlsplit(p) for p in paths if urlsplit(p).path == "/api/hook/session-start"]
    assert len(starts) == 1, paths
    return parse_qs(starts[0].query)


@pytest.mark.parametrize("run", HOOK_RUNNERS)
@pytest.mark.parametrize("origin,want", [
    ("https://example.com/owner/Widget-Tool.git", "Widget-Tool"),
    ("git@example.com:owner/widget.git", "widget"),
    ("ssh://git@example.com:2222/owner/widget/", "widget"),
    ("https://example.com/owner/repo.git//", "repo"),
    # No last component: the checkout's folder names it instead.
    ("git@example.com:", "checkout-folder"),
    ("https://example.com", "checkout-folder"),
    # A local origin is a path whose folder may be the user's: the checkout's
    # own name stands instead.
    ("/c/Users/<user>", "checkout-folder"),
    ("/srv/git/widget.git", "checkout-folder"),
    ("file:///srv/git/widget.git", "checkout-folder"),
    ("C:/repos/widget.git", "checkout-folder"),
    ("C:\\repos\\widget", "checkout-folder"),
    ("../widget", "checkout-folder"),
])
def test_session_start_sends_the_origin_repository_name(tmp_path, daemon, run, origin, want):
    repo = _checkout(tmp_path / "checkout-folder", origin)
    (repo / "src").mkdir()
    env = _env(tmp_path, daemon[0])
    assert _sent_query(daemon, run, repo / "src", env).get("project") == [want]


@pytest.mark.parametrize("run", HOOK_RUNNERS)
def test_a_worktree_sends_its_main_checkouts_name_not_its_folder(tmp_path, daemon, run):
    main = _checkout(tmp_path / "Main-Checkout")
    _git("-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q",
         "--allow-empty", "-m", "init", cwd=main)
    worktree = tmp_path / "worktrees" / "t3-0123abcd"
    _git("worktree", "add", "-q", "-b", "t3/branch", str(worktree), cwd=main)
    env = _env(tmp_path, daemon[0])
    assert _sent_query(daemon, run, worktree, env).get("project") == ["Main-Checkout"]


@pytest.mark.parametrize("run", HOOK_RUNNERS)
def test_a_bare_repository_sends_its_name_without_dot_git(tmp_path, daemon, run):
    bare = tmp_path / "widget.git"
    _git("-c", "init.defaultBranch=main", "init", "-q", "--bare", str(bare), cwd=tmp_path)
    env = _env(tmp_path, daemon[0])
    assert _sent_query(daemon, run, bare, env).get("project") == ["widget"]


@pytest.mark.parametrize("run", HOOK_RUNNERS)
def test_outside_a_repository_the_folder_name_is_sent_encoded(tmp_path, daemon, run):
    folder = tmp_path / "home" / "Notes & café"
    folder.mkdir(parents=True)
    env = _env(tmp_path, daemon[0])
    assert _sent_query(daemon, run, folder, env).get("project") == ["Notes & café"]


@pytest.mark.parametrize("run", HOOK_RUNNERS)
@pytest.mark.parametrize("where", ["home", "root"])
def test_home_and_a_filesystem_root_send_no_project(tmp_path, daemon, run, where):
    env = _env(tmp_path, daemon[0])
    cwd = Path(env["HOME"]) if where == "home" else Path(Path.cwd().anchor)
    query = _sent_query(daemon, run, cwd, env)
    assert "project" not in query, query
    # The near miss: the rest of the request is unchanged.
    assert query["session_id"] == ["sess-1"], query


@pytest.mark.parametrize("run", HOOK_RUNNERS)
def test_a_repository_at_home_never_sends_the_home_folders_name(tmp_path, daemon, run):
    env = _env(tmp_path, daemon[0])
    home = _checkout(Path(env["HOME"]))
    config = home / ".config"
    config.mkdir()
    assert "project" not in _sent_query(daemon, run, config, env)


@pytest.mark.parametrize("run", HOOK_RUNNERS)
@pytest.mark.parametrize("origin", ["https://example.com/someone/dotfiles.git",
                                    "/c/Users/<user>"])
def test_a_repository_at_home_sends_nothing_whatever_its_origin(tmp_path, daemon, run,
                                                                origin):
    env = _env(tmp_path, daemon[0])
    home = _checkout(Path(env["HOME"]), origin)
    config = home / ".config"
    config.mkdir()
    query = _sent_query(daemon, run, config, env)
    assert "project" not in query, query
    # The near miss: the same origin on a checkout below home names it.
    daemon[1].clear()
    nested = _checkout(Path(env["HOME"]) / "code" / "dotfiles-copy", origin)
    want = "dotfiles" if "://" in origin else "dotfiles-copy"
    assert _sent_query(daemon, run, nested, env).get("project") == [want]
