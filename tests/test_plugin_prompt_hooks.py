"""The two hooks a prompt waits for start the installed client, which does
their whole work (``pseudolife-mcp plugin-prompt note|board``), and keep a copy
of that work for a plugin whose client is missing or older.

Here: which of the two answers, that a prompt is never blocked and never shows
an error, and that both leave the same text and the same files. What each hook
says is in ``test_memory_changes_hook.py`` and
``test_coordination_turn_digest.py``, which run every row through both; where
the login goes is in ``test_token_file_address.py`` and
``test_codex_hook_connection.py``.
"""
from __future__ import annotations

import hashlib
import json
import os
import socket
import stat
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.hook_helpers import (HOOK_PROCESS_TIMEOUT, ROOT, bash_exe, connection_payload,
                                isolated_env, pwsh_run, write_connection, write_owner_only,
                                write_token_file)
from tests.native_client_stub import real_binary

REAL = real_binary()
needs_client = pytest.mark.skipif(
    REAL is None, reason="set PSEUDOLIFE_NATIVE_TEST_BINARY to a built native client")
SESSION = "11111111-2222-3333-4444-555555555555"
KEY = hashlib.sha256(SESSION.encode()).hexdigest()
NOTE = "Memory changed since your last turn:\n- 1 new lesson; newest: prefer: “x” → ü"
MAIL = "Coordination: 1 addressed message pending.\n- m1 from codex: “hello” → ü"
# PowerShell's is the form for Windows. Linux runs its rows too, but in the
# macOS job they would only cost time.
FORMS = ["bash"] if sys.platform == "darwin" else ["bash", "powershell"]
HOOKS = [(form, work) for form in FORMS for work in ("note", "board")]
PROXIES = ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY")


class Bank:
    """Answers each request with a cursor and ``NOTE``, after ``wait``."""

    def __init__(self, wait=0.0):
        self.requests = []
        self.logins = []
        bank = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                bank.requests.append(self.path)
                bank.logins.append(self.headers.get("Authorization"))
                time.sleep(wait)
                body = f"200.250000\n{NOTE}\n".encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_port}"

    def close(self):
        self.server.shutdown()
        self.server.server_close()


@pytest.fixture
def bank():
    served = Bank()
    yield served
    served.close()


def _env(tmp_path, url, client=None, **extra):
    digests = tmp_path / "digests"
    if not digests.exists():
        digests.mkdir(mode=0o700)
        (digests / f"{KEY}.txt").write_bytes(f"3\n{MAIL}\n".encode())
    env = isolated_env(tmp_path / "codex-home")
    for name in ("CLAUDE_PID", "CLAUDE_CODE_SESSION_ID", *PROXIES, *map(str.lower, PROXIES)):
        env.pop(name, None)
    env.update(PSEUDOLIFE_MCP_DAEMON_URL=url, PSEUDOLIFE_MCP_TOKEN="fixture-token",
               PSEUDOLIFE_DIGEST_DIR=str(digests))
    if client is not None:
        env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(client)
    env.update(extra)
    return env


def _prompt(hook, env, errors=None):
    """One prompt's hook: its output, with the PowerShell form's JSON read.
    Any exit code but 0 would show an error, and 2 would block the prompt.
    Text on stderr fails too, unless ``errors`` collects it."""
    form, work = hook
    payload = json.dumps({"session_id": SESSION, "prompt": "hi"}).encode()
    if form == "bash":
        script = {"note": "user-prompt-submit.sh", "board": "coordination-prompt.sh"}[work]
        result = subprocess.run([bash_exe(), str(ROOT / "plugin/hooks" / script)], input=payload,
                                env=env, capture_output=True, timeout=HOOK_PROCESS_TIMEOUT)
        assert result.returncode == 0, result.stderr
        if errors is None:
            assert result.stderr == b""
        else:
            errors.append(result.stderr)
        return result.stdout.decode()
    event = {"note": "UserPromptSubmit", "board": "CoordinationPrompt"}[work]
    result = pwsh_run("-File", ROOT / "plugin/hooks/lifecycle.ps1", "-Event", event,
                      input=payload, env=env, raw=True)
    assert result.stderr == b""
    out = result.stdout.decode("ascii")
    if not out.strip():
        return ""
    said = json.loads(out)["hookSpecificOutput"]
    assert said["hookEventName"] == "UserPromptSubmit"
    return said["additionalContext"] + "\n"


def _client(tmp_path, hook, code, says=""):
    """A client that notes what it is asked, prints ``says`` and exits."""
    folder = tmp_path / "client" / "bin"
    folder.mkdir(parents=True, exist_ok=True)
    log = tmp_path / "asked"
    if os.name == "nt" and hook[0] == "powershell":
        client = folder / "client.cmd"
        client.write_text(f'@echo %*>>"{log}"\n' + (f"@echo {says}\n" if says else "")
                          + f"@exit /b {code}\n")
    else:
        client = folder / "client"
        client.write_bytes((f'#!/bin/sh\necho "$*" >> \'{log.as_posix()}\'\n'
                            + (f"echo '{says}'\n" if says else "") + f"exit {code}\n").encode())
        client.chmod(0o755)
    return client


def _asked(tmp_path):
    log = tmp_path / "asked"
    return [line.strip() for line in log.read_text().splitlines()] if log.exists() else []


def _expected(hook):
    return {"note": NOTE, "board": MAIL}[hook[1]] + "\n"


def _again(tmp_path):
    """The next prompt finds the same mail unseen."""
    (tmp_path / "digests" / f"{KEY}.seen").unlink(missing_ok=True)


# ── who answers ────────────────────────────────────────────────────────────

@pytest.mark.parametrize("hook", HOOKS, ids="-".join)
def test_the_clients_answer_is_the_hooks_whole_answer(tmp_path, bank, hook):
    said = {"bash": "from the client", "powershell": json.dumps({"hookSpecificOutput": {
        "hookEventName": "UserPromptSubmit", "additionalContext": "from the client"}})}[hook[0]]
    client = _client(tmp_path, hook, 0, said)
    assert _prompt(hook, _env(tmp_path, bank.url, client)) == "from the client\n"
    assert _asked(tmp_path) == [f"plugin-prompt {hook[1]}" + " --json" * (hook[0] == "powershell")]
    assert bank.requests == []
    assert sorted(p.name for p in (tmp_path / "digests").iterdir()) == [f"{KEY}.txt"]


@pytest.mark.parametrize("hook", HOOKS, ids="-".join)
def test_an_older_client_is_asked_once_until_its_folder_changes(tmp_path, bank, hook):
    """It exits 2 for a mode it does not know: Claude Code would block the
    prompt for that, and each question would cost the start of a process."""
    client = _client(tmp_path, hook, 2)
    env = _env(tmp_path, bank.url, client)
    for _ in range(3):
        _again(tmp_path)
        assert _prompt(hook, env) == _expected(hook)
    assert len(_asked(tmp_path)) == 1
    # An install or a rollback renames files there; the clock may stand still
    # between the two on a coarse file system.
    later = time.time() + 5
    os.utime(client.parent, (later, later))
    _again(tmp_path)
    assert _prompt(hook, env) == _expected(hook)
    assert len(_asked(tmp_path)) == 2


@pytest.mark.parametrize("hook", HOOKS, ids="-".join)
def test_a_client_that_fails_leaves_the_work_to_the_script(tmp_path, bank, hook):
    """A failure of the moment, so the next prompt asks again."""
    client = _client(tmp_path, hook, 1)
    env = _env(tmp_path, bank.url, client)
    for _ in range(2):
        _again(tmp_path)
        assert _prompt(hook, env) == _expected(hook)
    assert len(_asked(tmp_path)) == 2


@pytest.mark.parametrize("code", [1, 2])
@pytest.mark.parametrize("hook", [hook for hook in HOOKS if hook[0] == "bash"], ids="-".join)
def test_a_declining_client_ends_no_script_that_stops_at_errors(tmp_path, bank, hook, code):
    """bash takes `set -e` from an exported SHELLOPTS. The script would end with
    the client's exit code, and with 2 Claude Code blocks the prompt."""
    env = _env(tmp_path, bank.url, _client(tmp_path, hook, code), SHELLOPTS="errexit")
    assert _prompt(hook, env) == _expected(hook)
    assert len(_asked(tmp_path)) == 1


# The crash is a script's, which PowerShell on Windows does not start.
@pytest.mark.parametrize("hook, damage", [
    pytest.param(hook, damage, id="-".join((*hook, damage.replace(" ", "-"))),
                 marks=needs_client if damage == "cut" else ())
    for hook in HOOKS for damage in ("empty", "no program", "cut", "crash")
    if (hook[0], damage) != ("powershell", "crash")])
def test_a_damaged_client_leaves_the_work_to_the_script(tmp_path, bank, hook, damage):
    """bash runs an empty file as a script that succeeds, and reports a program
    that a signal ended on its own stderr, not on the program's."""
    client = tmp_path / ("client.exe" if os.name == "nt" else "client")
    if damage == "crash":
        client = tmp_path / "client"
        client.write_bytes(b"#!/bin/sh\nkill -SEGV $$\n")
    elif damage == "cut":
        whole = REAL.read_bytes()
        client.write_bytes(whole[:len(whole) // 2])
    else:
        client.write_bytes(b"\x7fELF cut off" if damage == "no program" else b"")
    client.chmod(0o755)
    assert _prompt(hook, _env(tmp_path, bank.url, client)) == _expected(hook)


@pytest.mark.parametrize("hook", HOOKS, ids="-".join)
def test_without_the_digest_folder_no_client_is_asked(tmp_path, hook):
    """An older client's refusal could not be remembered there, and two first
    prompts of a new installation would race to create the folder."""
    client = _client(tmp_path, hook, 2)
    env = _env(tmp_path, "http://127.0.0.1:1", client)
    (tmp_path / "digests" / f"{KEY}.txt").unlink()
    (tmp_path / "digests").rmdir()
    for _ in range(2):
        assert _prompt(hook, env) == ""
    assert _asked(tmp_path) == []


@pytest.mark.skipif(os.name == "nt", reason="Windows has no execute permission")
@pytest.mark.parametrize("hook", [hook for hook in HOOKS if hook[0] == "bash"], ids="-".join)
def test_a_launcher_that_may_not_run_is_quiet(tmp_path, bank, hook):
    client = _client(tmp_path, hook, 0, "from the client")
    client.chmod(0o644)
    assert _prompt(hook, _env(tmp_path, bank.url, client)) == _expected(hook)


def test_the_note_of_an_https_bank_is_the_scripts(tmp_path):
    """The client's limits do not cover a TLS handshake that stalls."""
    client = _client(tmp_path, ("bash", "note"), 0, "from the client")
    env = _env(tmp_path, "https://127.0.0.1:1", client)
    assert _prompt(("bash", "note"), env) == ""
    assert _asked(tmp_path) == []


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize("variable", ["HTTP_PROXY", "http_proxy", "ALL_PROXY"])
def test_a_note_behind_a_proxy_is_the_scripts(tmp_path, bank, form, variable):
    """curl and .NET follow the proxy settings; the client's request goes
    straight to the bank, which may not be reachable that way."""
    if form == "powershell":   # Windows, its only platform, ignores the case
        variable = variable.upper()
    for work, asked in (("note", 0), ("board", 1)):
        hook = (form, work)
        client = _client(tmp_path, hook, 1)
        env = _env(tmp_path, bank.url, client, NO_PROXY="127.0.0.1", no_proxy="127.0.0.1",
                   **{variable: "http://127.0.0.1:9"})
        assert _prompt(hook, env) == _expected(hook)
        assert len(_asked(tmp_path)) == asked


# ── the built client ───────────────────────────────────────────────────────

@needs_client
@pytest.mark.parametrize("hook", [hook for hook in HOOKS if hook[0] == "bash"], ids="-".join)
@pytest.mark.skipif(os.name == "nt", reason="Git Bash puts its own tools on PATH")
def test_the_built_client_answers_without_the_scripts_tools(tmp_path, bank, hook):
    """No cat, grep or curl here: the script's copy could not say this."""
    (tmp_path / "no-tools").mkdir()
    bash = bash_exe()
    env = _env(tmp_path, bank.url, REAL, PATH=str(tmp_path / "no-tools"))
    script = {"note": "user-prompt-submit.sh", "board": "coordination-prompt.sh"}[hook[1]]
    result = subprocess.run([bash, str(ROOT / "plugin/hooks" / script)],
                            input=json.dumps({"session_id": SESSION}).encode(), env=env,
                            capture_output=True, timeout=HOOK_PROCESS_TIMEOUT)
    assert (result.returncode, result.stdout.decode(), result.stderr) == (0, _expected(hook), b"")


def _states(tmp_path):
    """What the board hook can find, as (name, files beside the digest)."""
    mail = f"3\n{MAIL}\n"
    return {
        "new mail": {"txt": mail},
        "Windows line ends": {"txt": mail.replace("\n", "\r\n")},
        "no line end": {"txt": f"3\n{MAIL}"},
        "seen mail": {"txt": mail, "seen": "3\n"},
        "older mark": {"txt": mail, "seen": "2\r\n"},
        "damaged mark": {"txt": mail, "seen": "x\n"},
        "seen, asked again": {"txt": mail, "seen": "3\n", "reprint": "3\n"},
        "seen since it was asked again": {"txt": mail, "seen": "3\n", "reprint": "2\n"},
        "asked again without a mark": {"txt": mail, "seen": "3\n", "reprint": ""},
        "nothing to say": {"txt": "4\n", "seen": "3\n"},
        "no number": {"txt": f"x\n{MAIL}\n"},
        "empty": {"txt": ""},
        "no digest": {"reprint": "3\n"},
        "a counted turn": {"txt": mail, "turn-seq": "41\n"},
        "a damaged count": {"txt": mail, "turn-seq": "4x\n"},
        "a count at its end": {"txt": mail, "turn-seq": "999999999999\n"},
    }


@needs_client
@pytest.mark.parametrize("form", FORMS)
def test_client_and_script_leave_the_same_text_and_files(tmp_path, form):
    def run(name, files, client):
        place = tmp_path / f"{name}-{'client' if client else 'script'}"
        env = _env(place_dir(place), "http://127.0.0.1:1", client)
        digests = place / "digests"
        (digests / f"{KEY}.txt").unlink()
        for suffix, text in files.items():
            (digests / f"{KEY}.{suffix}").write_bytes(text.encode())
        said = _prompt((form, "board"), env)
        left = {}
        for path in digests.iterdir():
            text = path.read_bytes().decode()
            if path.suffix == ".turn":
                assert abs(int(text) - time.time()) < HOOK_PROCESS_TIMEOUT
                text = "now"
            if path.name == "ledger.log":
                # How much was printed is in bytes or characters, by the locale.
                text = [(*line.split("\t")[1:4], line.split("\t")[4] != "0")
                        for line in text.splitlines()]
            left[path.name] = text
            if os.name != "nt" and path.name.split(".", 1)[-1] not in files and form == "bash":
                assert stat.S_IMODE(path.stat().st_mode) == 0o600, path.name
        return said, left

    def place_dir(place):
        place.mkdir()
        return place

    for name, files in _states(tmp_path).items():
        assert run(name, files, REAL) == run(name, files, None), name


@needs_client
@pytest.mark.parametrize("form", [[], ["--json"]], ids=["text", "json"])
def test_mail_that_could_not_be_printed_is_shown_at_the_next_prompt(tmp_path, form):
    """The host cancelled the prompt and closed the pipe, while the digest was
    to be shown again after a resume."""
    env = _env(tmp_path, "http://127.0.0.1:1")
    digests = tmp_path / "digests"
    for suffix in ("seen", "reprint"):
        (digests / f"{KEY}.{suffix}").write_text("3\n")

    def prompt(stdout):
        return subprocess.run([str(REAL), "plugin-prompt", "board", *form], env=env, stdout=stdout,
                              input=json.dumps({"session_id": SESSION}).encode(),
                              stderr=subprocess.PIPE, timeout=HOOK_PROCESS_TIMEOUT)

    reader, writer = os.pipe()
    os.close(reader)
    try:
        cancelled = prompt(writer)
    finally:
        os.close(writer)
    assert (cancelled.returncode, cancelled.stderr) == (0, b"")
    assert (digests / f"{KEY}.reprint").exists()
    assert b"1 addressed message" in prompt(subprocess.PIPE).stdout
    assert not (digests / f"{KEY}.reprint").exists()


@needs_client
@pytest.mark.parametrize("form", FORMS)
def test_mail_whose_mark_cannot_be_saved_is_shown_as_the_script_shows_it(tmp_path, form):
    """A folder in the mark's place, for a full disk. PowerShell's script saves
    the mark first and says nothing; bash prints first, at each prompt."""
    env = _env(tmp_path, "http://127.0.0.1:1")
    (tmp_path / "digests" / f"{KEY}.seen").mkdir()
    for client in (REAL, tmp_path / "none"):
        env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(client)
        said = [_prompt((form, "board"), env, []) for _ in range(2)]
        assert said == [MAIL + "\n" if form == "bash" else ""] * 2, client


@needs_client
@pytest.mark.parametrize("form", FORMS)
def test_a_refused_login_is_the_scripts_to_explain(tmp_path, bank, form):
    """The script names the reason and the fix, so the client leaves it stdin."""
    login = tmp_path / "login" / "bank.token"
    write_token_file(login, "file-token\n")
    write_token_file(login.with_name("pseudolife-bank-address"), "http://127.0.0.1:1\n")
    env = _env(tmp_path, bank.url, REAL, PSEUDOLIFE_MCP_TOKEN_FILE=str(login))
    assert _declines(env, form)
    said = []
    assert _prompt((form, "note"), env, said) == ""
    assert bank.requests == []
    assert form == "powershell" or b"fix:" in said[0]


@needs_client
@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize("saved", [False, True], ids=["variable", "saved"])
def test_the_login_an_installer_wrote_is_the_clients(tmp_path, bank, form, saved):
    """The ordinary installation gets the short wait. What the client leaves to
    the script would be exit code 1."""
    login = tmp_path / ".pseudolife-mcp" / "laptop.token"
    env = _env(tmp_path, bank.url)
    del env["PSEUDOLIFE_SHIM_LAUNCHER"]
    wrote = subprocess.run([str(REAL), "installer", "credentials", "write-token-file", "--path",
                            str(login), "--daemon-url", bank.url], input=b"written-token\n", env=env,
                           capture_output=True, timeout=HOOK_PROCESS_TIMEOUT)
    assert login.is_file(), wrote
    if saved:
        env["PSEUDOLIFE_CODEX_HOOK"] = "1"
        write_connection(tmp_path / "codex-home/pseudolife/connection.json",
                         connection_payload(bank.url, str(login)))
    else:
        env["PSEUDOLIFE_MCP_TOKEN_FILE"] = str(login)
    result = subprocess.run([str(REAL), "plugin-prompt", "note", *["--json"] * (form != "bash")],
                            input=json.dumps({"session_id": SESSION}).encode(), env=env,
                            capture_output=True, timeout=HOOK_PROCESS_TIMEOUT)
    assert (result.returncode, result.stderr) == (0, b"")
    assert "1 new lesson" in result.stdout.decode()
    assert bank.logins == ["Bearer written-token"]


def _said_and_sent(bank, form, env):
    """The note, what the script said on stderr and the logins the bank saw."""
    bank.logins.clear()
    errors = []
    return _prompt((form, "note"), env, errors), errors, list(bank.logins)


@needs_client
@pytest.mark.skipif(os.name == "nt", reason="a link needs a privilege on Windows")
@pytest.mark.parametrize("form", FORMS)
def test_a_token_file_behind_a_link_is_the_scripts_to_find(tmp_path, bank, form):
    """For the system, `..` after a link is the folder above the link's target;
    read as text it is another one, with another login."""
    (tmp_path / "real" / "inner").mkdir(parents=True)
    (tmp_path / "link").symlink_to(tmp_path / "real" / "inner")
    write_token_file(tmp_path / "real" / "bank.token", "followed\n")
    write_token_file(tmp_path / "bank.token", "as-text\n")
    # In the installed client's place, which answers the script's question about
    # the link. (The build itself, named there, would look for its runtimes.)
    for name, decline in (("older", '[ "$1" != plugin-prompt ] || exit 2\n'), ("current", "")):
        (tmp_path / name).write_text(f'#!/bin/sh\n{decline}exec "{REAL}" "$@"\n')
        (tmp_path / name).chmod(0o755)
    env = _env(tmp_path, bank.url, tmp_path / "older",
               PSEUDOLIFE_MCP_TOKEN_FILE=f"{tmp_path}/link/../bank.token")
    today = _said_and_sent(bank, form, env)
    (tmp_path / "digests" / f"{KEY}.mark").unlink(missing_ok=True)
    env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(tmp_path / "current")
    assert _declines(env, form)
    assert _said_and_sent(bank, form, env) == today
    assert form == "powershell" or today[2] == ["Bearer followed"]


@needs_client
@pytest.mark.parametrize("form", FORMS)
def test_a_saved_login_only_the_script_reads_still_counts_first(tmp_path, bank, form):
    """PowerShell's script reads UTF-16. The client does not, and must not send
    the login that Codex inherited for the same address in its place."""
    saved, inherited = tmp_path / "saved.token", tmp_path / "inherited.token"
    write_owner_only(saved, "saved-token".encode("utf-16"))
    write_token_file(inherited, "inherited-token\n")
    write_connection(tmp_path / "codex-home/pseudolife/connection.json",
                     connection_payload(bank.url, saved.as_posix()))
    env = _env(tmp_path, bank.url, tmp_path / "none", PSEUDOLIFE_CODEX_HOOK="1",
               PSEUDOLIFE_MCP_TOKEN_FILE=str(inherited))
    today = _said_and_sent(bank, form, env)
    env["PSEUDOLIFE_SHIM_LAUNCHER"] = str(REAL)
    assert _declines(env, form)
    (tmp_path / "digests" / f"{KEY}.mark").unlink(missing_ok=True)
    now = _said_and_sent(bank, form, env)
    assert (now[0], now[2]) == (today[0], today[2])
    assert form == "bash" or now[2] == ["Bearer saved-token"]


@needs_client
@pytest.mark.parametrize("work", ["note", "board"])
def test_the_client_uses_the_folder_the_script_uses(tmp_path, bank, work):
    """Git Bash lets HOME name another folder than the Windows profile, where
    the client looks when it is not told."""
    env = _env(tmp_path, bank.url, REAL)
    del env["PSEUDOLIFE_DIGEST_DIR"]
    for name in ("home", "profile"):
        folder = tmp_path / name / ".pseudolife-mcp" / "digests"
        folder.mkdir(parents=True, mode=0o700)
        (folder / f"{KEY}.txt").write_bytes(f"3\nmail in {name}\n".encode())
        (folder / f"{KEY}.mark").write_text({"home": "1.0\n", "profile": "2.0\n"}[name])
    env.update(HOME=str(tmp_path / "home"), USERPROFILE=str(tmp_path / "profile"))
    assert _prompt(("bash", work), env) == (NOTE if work == "note" else "mail in home") + "\n"
    if work == "note":
        assert [request.split("since=")[1] for request in bank.requests] == ["1.0"]
        marks = [(tmp_path / name / ".pseudolife-mcp/digests" / f"{KEY}.mark").read_text()
                 for name in ("home", "profile")]
        assert marks == ["200.250000\n", "2.0\n"]


@needs_client
@pytest.mark.parametrize("form", FORMS)
def test_a_token_no_header_can_hold_is_left_to_the_script(tmp_path, bank, form):
    """PowerShell's script skips the byte order mark that some editors put at
    the start of a file. Without the mark the client answers."""
    login = tmp_path / "bank.token"
    env = _env(tmp_path, bank.url, REAL, PSEUDOLIFE_MCP_TOKEN_FILE=str(login))
    write_token_file(login, "\ufefffile-token\n")
    assert _declines(env, form)
    assert bank.requests == []
    if form == "powershell":
        assert _prompt((form, "note"), env) == NOTE + "\n"
        assert bank.logins == ["Bearer file-token"]
    write_token_file(login, "file-token\n")
    result = subprocess.run([str(REAL), "plugin-prompt", "note"], env=env, capture_output=True,
                            input=json.dumps({"session_id": SESSION + "x"}).encode(),
                            timeout=HOOK_PROCESS_TIMEOUT)
    assert (result.returncode, result.stdout.decode()) == (0, NOTE + "\n")
    assert bank.logins[-1] == "Bearer file-token"


@needs_client
@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize("saved", [False, True], ids=["variable", "saved"])
def test_the_client_leaves_an_https_bank_to_the_script(tmp_path, form, saved):
    with socket.socket() as silent:
        silent.bind(("127.0.0.1", 0))
        silent.listen()
        silent.settimeout(0.2)
        url = f"https://127.0.0.1:{silent.getsockname()[1]}"
        env = _env(tmp_path, url, REAL)
        if saved:
            env.pop("PSEUDOLIFE_MCP_DAEMON_URL")
            env["PSEUDOLIFE_CODEX_HOOK"] = "1"
            write_connection(tmp_path / "codex-home/pseudolife/connection.json",
                             connection_payload(url, ""))
        assert _declines(env, form)
        with pytest.raises(TimeoutError):
            silent.accept()


@needs_client
@pytest.mark.parametrize("hook", HOOKS, ids="-".join)
def test_a_folder_the_client_does_not_find_is_left_to_the_script(tmp_path, bank, hook):
    """The script asks only when it sees the folder, and Git Bash rewrites the
    names it hands to a Windows program."""
    env = _env(tmp_path, bank.url, PSEUDOLIFE_DIGEST_DIR=str(tmp_path / "gone"))
    assert _declines(env, *hook)
    assert bank.requests == []


def _declines(env, form, work="note"):
    """Exit code 1 without a word, and stdin still there for the script."""
    reader, writer = os.pipe()
    os.write(writer, b"left for the script")
    os.close(writer)
    try:
        result = subprocess.run([str(REAL), "plugin-prompt", work, *["--json"] * (form != "bash")],
                                env=env, stdin=reader, capture_output=True,
                                timeout=HOOK_PROCESS_TIMEOUT)
        left = os.read(reader, 100)
    finally:
        os.close(reader)
    return (result.returncode, result.stdout, left) == (1, b"", b"left for the script")


@needs_client
@pytest.mark.parametrize("form", FORMS)
def test_a_bank_that_answers_late_is_still_heard(tmp_path, form):
    served = Bank(wait=1.0)
    try:
        assert _prompt((form, "note"), _env(tmp_path, served.url, REAL)) == NOTE + "\n"
    finally:
        served.close()
    assert len(served.requests) == 1


@needs_client
@pytest.mark.parametrize("form", FORMS)
def test_a_bank_that_never_answers_is_asked_once(tmp_path, form):
    """The client's two seconds are the whole wait: the script would need two
    more, and the hook has five."""
    served = Bank(wait=8.0)
    mark = tmp_path / "digests" / f"{KEY}.mark"
    env = _env(tmp_path, served.url, REAL)
    mark.write_text("100.500000\n")
    try:
        assert _prompt((form, "note"), env) == ""
    finally:
        served.close()
    assert len(served.requests) == 1
    assert mark.read_text() == "100.500000\n"


@needs_client
@pytest.mark.parametrize("host", ["127.0.0.1", "localhost"])
def test_a_closed_port_costs_no_retry(tmp_path, host):
    """Windows reports the refusal on loopback only after about two seconds
    (issue #2330). The client alone, so that no shell's start counts."""
    with socket.socket() as free:
        free.bind(("127.0.0.1", 0))
        port = free.getsockname()[1]
    env = _env(tmp_path, f"http://{host}:{port}")
    took = []
    for _ in range(3):
        started = time.monotonic()
        result = subprocess.run([str(REAL), "plugin-prompt", "note"], env=env, capture_output=True,
                                input=json.dumps({"session_id": SESSION}).encode(),
                                timeout=HOOK_PROCESS_TIMEOUT)
        took.append(time.monotonic() - started)
        assert (result.returncode, result.stdout, result.stderr) == (0, b"", b"")
    assert min(took) < 1.5, took


@needs_client
@pytest.mark.parametrize("arguments", [[], ["mail"], ["note", "--text"], ["note", "board"]])
def test_an_unknown_request_leaves_stdin_to_the_script(tmp_path, arguments):
    """A later plugin may ask for more than this client knows."""
    result = subprocess.run([str(REAL), "plugin-prompt", *arguments], stdin=subprocess.DEVNULL,
                            env=_env(tmp_path, "http://127.0.0.1:1"), capture_output=True,
                            timeout=HOOK_PROCESS_TIMEOUT)
    assert (result.returncode, result.stdout) == (2, b"")
