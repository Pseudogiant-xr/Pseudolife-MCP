"""A token file that Pseudolife stores for a bank names the bank's address.

It lies in a folder of that address, and the file ``pseudolife-bank-address``
beside it holds the address in one line. Everything that sends the token
compares the two first: the client, each plugin hook in bash, and
``lifecycle.ps1``. A recording bank stands at the address in use, and one
table runs through every sender. A token file in a folder that Pseudolife made
for a bank is used only with that file beside it.

The comparison itself has one implementation, in the client
(``rust/shim/src/bank_address.rs``). A hook decides alone only when the line
is the address it is about to use, letter for letter; it asks the client about
anything else (``pseudolife-mcp token-address-check``).

The rows that need the client run with the build that
``PSEUDOLIFE_NATIVE_TEST_BINARY`` names.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import socket
import subprocess
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread

import pytest

from tests import native_client_stub
from tests.hook_helpers import (HOOK_PROCESS_TIMEOUT, ROOT, bash_exe, isolated_env, pwsh_run,
                                write_token_file)

HOOKS = ROOT / "plugin" / "hooks"
REAL = native_client_stub.real_binary()
WINDOWS = os.name == "nt"
BESIDE = "pseudolife-bank-address"
TOKEN = "fixture-stored-token"
SESSION = "cf225c95-1abe-4d54-8cc8-6f91b707d3ad"
CHILD = "0f0e0d0c-1abe-4d54-8cc8-6f91b707d3ad"
AGENT = "e190deba1636486e9dade03e481bae59"
ELSEWHERE = "http://127.0.0.1:1"

needs_client = pytest.mark.skipif(
    REAL is None, reason="set PSEUDOLIFE_NATIVE_TEST_BINARY to a built native client")


class _V6Server(ThreadingHTTPServer):
    address_family = socket.AF_INET6


class Bank:
    """Records every request with its bearer and answers each with 200."""

    def __init__(self):
        self.requests = []
        bank = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def _record(self):
                self.rfile.read(int(self.headers.get("Content-Length") or 0))
                bank.requests.append((self.command, self.path.split("?")[0],
                                      self.headers.get("Authorization")))
                body = (json.dumps({"status": "ok", "auth": True}).encode()
                        if self.path == "/health" else b"allow\n")
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            do_GET = do_POST = do_DELETE = _record

        self.servers = [ThreadingHTTPServer(("127.0.0.1", 0), Handler)]
        self.port = self.servers[0].server_port
        # `localhost` is tried at ::1 first, and Windows takes two seconds
        # to report a refusal there: more than a hook waits. So answer there
        # too, where this host has it and the port is free.
        try:
            self.servers.append(_V6Server(("::1", self.port), Handler))
        except OSError:
            pass
        for server in self.servers:
            Thread(target=server.serve_forever, daemon=True).start()

    @property
    def bearers(self):
        return [bearer for _, _, bearer in self.requests if bearer]

    def close(self):
        for server in self.servers:
            server.shutdown()
            server.server_close()


@pytest.fixture
def bank():
    served = Bank()
    yield served
    served.close()


# ── the senders ────────────────────────────────────────────────────────────

BASH = {
    "session-start.sh": [],
    "session-start.sh memory-policy": ["memory-policy"],
    "user-prompt-submit.sh": [],
    "coordination-start.sh": [],
    "session-end.sh": [],
    "subagent-board.sh": ["start"],
    "stop-wake.sh": [],
}
NATIVE = ["SessionStart", "MemoryPolicy", "UserPromptSubmit", "CoordinationStart", "SessionEnd",
          "Stop", "SubagentStop"]
HOOK_SENDERS = [*BASH, *(f"lifecycle.ps1 {event}" for event in NATIVE)]
# The prompt hook where the installed client does its work. In the rows above
# its script does, as with a client older than that.
BY_CLIENT = ["user-prompt-submit.sh by client", "lifecycle.ps1 UserPromptSubmit by client"]
SENDERS = ["client", *HOOK_SENDERS, *BY_CLIENT]
WITHOUT_ASKING = [*HOOK_SENDERS, *(pytest.param(name, marks=needs_client) for name in BY_CLIENT)]
# These hooks say nothing on stderr, whatever happens.
QUIET = {"stop-wake.sh", "subagent-board.sh", *HOOK_SENDERS[len(BASH):], BY_CLIENT[1]}


def _folder(path: Path) -> Path:
    """A folder only this user may write, whatever the umask."""
    path.mkdir(parents=True)
    path.chmod(0o700)
    return path


def _stand_in(folder: Path, sender: str) -> Path:
    """The installed client's place: a script that runs the built one.
    (Naming the build itself would make it a launcher without runtimes.)
    Where the script does the prompt hook's work, it declines that."""
    older = sender not in BY_CLIENT
    if WINDOWS and sender.startswith("lifecycle.ps1"):
        script = folder / "client.cmd"
        script.write_text(('@if "%1"=="plugin-prompt" exit /b 2\n' if older else "")
                          + f'@"{REAL}" %*\n')
    else:
        script = folder / "client"
        script.write_bytes(("#!/bin/sh\n" + ('[ "$1" != plugin-prompt ] || exit 2\n' if older else "")
                            + f'exec "{REAL.as_posix()}" "$@"\n').encode())
        script.chmod(0o700)
    return script


def _send(sender: str, tmp_path: Path, url: str, token_file: Path | None,
          launcher: Path | None = None, cwd: Path | None = None,
          **extra) -> subprocess.CompletedProcess:
    """Run one sender once, as its host runs it."""
    if sender in BY_CLIENT:
        launcher, sender = launcher or _stand_in(tmp_path, sender), sender.removesuffix(" by client")
    digests = tmp_path / "digests"
    if not digests.exists():
        _folder(digests)
        for subject in (SESSION, CHILD):
            key = hashlib.sha256(subject.encode()).hexdigest()
            (digests / f"{key}.agent").write_bytes(AGENT.encode() + b"\n")
    env = isolated_env(tmp_path / "codex-home")
    for name in ("CLAUDECODE", "CLAUDE_PID", "CLAUDE_CODE_SESSION_ID", "PSEUDOLIFE_SHIM_RUNTIMES",
                 "PSEUDOLIFE_AGENT_COORDINATION", "PSEUDOLIFE_AGENT_WAKE_HOOK"):
        env.pop(name, None)
    env.update({"PSEUDOLIFE_DIGEST_DIR": str(digests), "PSEUDOLIFE_MCP_DAEMON_URL": url,
                "PSEUDOLIFE_MCP_NO_SPAWN": "1", "NO_PROXY": "127.0.0.1,localhost",
                "PSEUDOLIFE_SHIM_LAUNCHER": str(launcher or tmp_path / "no-client")})
    if token_file is not None:
        env["PSEUDOLIFE_MCP_TOKEN_FILE"] = str(token_file)
    env.update(extra)
    payload = json.dumps({"session_id": SESSION, "agent_id": CHILD, "agent_type": "general-purpose",
                          "source": "startup", "reason": "exit", "cwd": str(tmp_path)})
    if sender == "client":
        home = tmp_path / "home"
        if not home.exists():
            _folder(home)
        env.pop("PSEUDOLIFE_SHIM_LAUNCHER")
        env.update({"HOME": str(home), "USERPROFILE": str(home),
                    "LOCALAPPDATA": str(home / "local"), "XDG_DATA_HOME": str(home / "share")})
        # Its input is at its end, so it leaves once its start is over.
        return subprocess.run([str(REAL)], input="", env=env, capture_output=True, text=True,
                              timeout=HOOK_PROCESS_TIMEOUT)
    if sender.startswith("lifecycle.ps1"):
        return pwsh_run("-File", HOOKS / "lifecycle.ps1", "-Event", sender.split()[1],
                        input=payload, env=env)
    if sender == "stop-wake.sh":
        env["PSEUDOLIFE_CODEX_HOOK"] = "1"
    if sender == "subagent-board.sh":
        env.update({"CLAUDECODE": "1", "CLAUDE_CODE_SESSION_ID": SESSION})
    return subprocess.run([bash_exe(), str(HOOKS / sender.split()[0]), *BASH[sender]],
                          input=payload, env=env, capture_output=True, text=True,
                          cwd=cwd, timeout=HOOK_PROCESS_TIMEOUT)


def _stored(tmp_path: Path, beside: bytes | None, name: str = BESIDE) -> Path:
    """A token file, with ``beside`` in the file that names its address."""
    folder = _folder(tmp_path / "stored")
    token_file = folder / "claude-code.token"
    write_token_file(token_file, TOKEN)
    if beside is not None:
        write_token_file(folder / name, beside.decode())
    return token_file


def _linked(tmp_path: Path, token_file: Path) -> Path:
    """The same file through a link of the user's own to its folder."""
    link = tmp_path / "linked"
    if WINDOWS:
        subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(token_file.parent)],
                       check=True, capture_output=True)
    else:
        tmp_path.chmod(0o700)
        link.symlink_to(token_file.parent, target_is_directory=True)
    return link / token_file.name


def _in_use(sender: str, port: int) -> tuple[str, str]:
    """An address in capitals with a slash, and the one it is. The hooks
    take a scheme only in small letters, so there the host is in capitals."""
    if sender == "client":
        return f"HTTP://127.0.0.1:{port}/", f"http://127.0.0.1:{port}"
    return f"http://LOCALHOST:{port}/", f"http://localhost:{port}"


def _said(result: subprocess.CompletedProcess):
    """Its output, whatever order PowerShell writes the fields in."""
    return json.loads(result.stdout) if result.stdout.startswith("{") else result.stdout


# ── what a sender does with the pair ───────────────────────────────────────

@needs_client
@pytest.mark.parametrize("reached", ["directly", "through-a-link"])
@pytest.mark.parametrize("sender", SENDERS)
def test_a_token_goes_only_to_the_address_beside_it(tmp_path, bank, sender, reached):
    url, canonical = _in_use(sender, bank.port)
    token_file = _stored(tmp_path, f"{canonical}\n".encode())
    used = _linked(tmp_path, token_file) if reached == "through-a-link" else token_file
    launcher = _stand_in(tmp_path, sender)

    # The control: this pair belongs together, so the token arrives.
    result = _send(sender, tmp_path, url, used, launcher)
    assert set(bank.bearers) == {f"Bearer {TOKEN}"}, result.stderr
    bank.requests.clear()

    write_token_file(token_file.with_name(BESIDE), f"{ELSEWHERE}\n")
    result = _send(sender, tmp_path, url, used, launcher)
    assert bank.requests == [], result.stderr
    assert TOKEN not in result.stdout + result.stderr
    if sender not in QUIET:
        # Both addresses, and the one command that settles it.
        assert ELSEWHERE in result.stderr and canonical in result.stderr, result.stderr
        assert f"pseudolife-mcp connect {canonical} " in result.stderr, result.stderr


@pytest.mark.parametrize("sender", WITHOUT_ASKING)
def test_the_plain_case_never_asks_the_client(tmp_path, bank, sender):
    """No client is installed for the scripts here. With nothing beside the token file, or
    with the address in use letter for letter, the hook decides alone."""
    url = f"http://127.0.0.1:{bank.port}"
    token_file = _stored(tmp_path, None)
    _send(sender, tmp_path, url, token_file)
    assert set(bank.bearers) == {f"Bearer {TOKEN}"}
    bank.requests.clear()
    write_token_file(token_file.with_name(BESIDE), f"{url}\n")
    _send(sender, tmp_path, url, token_file)
    assert set(bank.bearers) == {f"Bearer {TOKEN}"}


@pytest.mark.parametrize("sender", WITHOUT_ASKING)
def test_a_hook_that_may_not_send_ends_as_with_an_unusable_token_file(tmp_path, bank, sender):
    url = f"http://127.0.0.1:{bank.port}"
    today = _send(sender, tmp_path, url, tmp_path / "no-such-token")
    assert bank.requests == []
    token_file = _stored(tmp_path, f"{ELSEWHERE}\n".encode())
    result = _send(sender, tmp_path, url, token_file)
    assert bank.requests == []
    assert (result.returncode, _said(result)) == (today.returncode, _said(today))


# ── the comparison: one table for the client's answer and for a hook ───────

SAME = [
    ("as it is", "http://127.0.0.1:{port}", "http://127.0.0.1:{port}\n"),
    ("no line end", "http://127.0.0.1:{port}", "http://127.0.0.1:{port}"),
    ("a Windows line end", "http://127.0.0.1:{port}", "http://127.0.0.1:{port}\r\n"),
    ("capitals and a slash", "http://LOCALHOST:{port}/", "http://localhost:{port}\n"),
    ("a leading zero", "http://127.0.0.1:0{port}", "http://127.0.0.1:{port}\n"),
]
OTHER = [
    ("another port", "http://127.0.0.1:1\n"),
    ("another name for this machine", "http://localhost:{port}\n"),
    ("another scheme", "https://127.0.0.1:{port}\n"),
    ("the beginning of it", "http://127.0.0.1:{cut}\n"),
    ("more than it", "http://127.0.0.1.example.com:{port}\n"),
]
DAMAGED = [
    ("empty", ""),
    ("cut off", "http://127.0"),
    ("other text", "12 Example Street\n"),
    ("not the canonical spelling", "HTTP://127.0.0.1:{port}/\n"),
    ("two lines", "http://127.0.0.1:{port}\nhttp://127.0.0.1:1\n"),
    ("two line ends", "http://127.0.0.1:{port}\n\n"),
    ("the address in use in its own spelling", "http://LOCALHOST:{port}\n"),
    ("too long", "http://127.0.0.1:{port}" + "0" * 5000 + "\n"),
    ("a folder", None),
]


# What a hook decides by itself, and what it asks the client: the rest of the
# table is the client's comparison, which has one implementation.
ASKED_BY_HOOKS = {"a Windows line end", "capitals and a slash", "the beginning of it", "empty",
                  "two lines", "two line ends", "the address in use in its own spelling",
                  "a folder"}


def _table():
    rows = [("same", name, url, beside, "sent") for name, url, beside in SAME]
    rows += [("other", name, "http://127.0.0.1:{port}", beside, "other") for name, beside in OTHER]
    # The last one is in use as it is written there, and still no canonical
    # address: the file is not one that Pseudolife wrote.
    rows += [("damaged", name, "http://LOCALHOST:{port}" if "LOCALHOST" in (beside or "")
              else "http://127.0.0.1:{port}", beside, "damaged") for name, beside in DAMAGED]
    assert ASKED_BY_HOOKS <= {row[1] for row in rows}
    for kind, name, url, beside, verdict in rows:
        senders = ["client"]
        if name in ASKED_BY_HOOKS:
            senders += ["session-end.sh", "lifecycle.ps1 SessionEnd"]
        for sender in senders:
            yield pytest.param(sender, url, beside, verdict, id=f"{sender}: {kind}: {name}")


@needs_client
@pytest.mark.parametrize("sender, url, beside, verdict", _table())
def test_every_spelling_gets_one_verdict(tmp_path, bank, sender, url, beside, verdict):
    fill = {"port": bank.port, "cut": str(bank.port)[:-1]}
    token_file = _stored(tmp_path, None)
    if beside is None:
        token_file.with_name(BESIDE).mkdir()
    else:
        write_token_file(token_file.with_name(BESIDE), beside.format(**fill))
    result = _send(sender, tmp_path, url.format(**fill), token_file, _stand_in(tmp_path, sender))
    if verdict == "sent":
        assert set(bank.bearers) == {f"Bearer {TOKEN}"}, result.stderr
        return
    assert bank.requests == [], result.stderr
    if sender not in QUIET:
        assert ("damaged" in result.stderr) is (verdict == "damaged"), result.stderr
        assert re.search("pseudolife-mcp connect http://(127.0.0.1|localhost):", result.stderr), result.stderr


@pytest.mark.parametrize("sender", ["session-end.sh", "lifecycle.ps1 SessionEnd",
                                    pytest.param("client", marks=needs_client)])
def test_a_file_of_the_users_own_beside_the_token_is_never_looked_at(tmp_path, bank, sender):
    token_file = _stored(tmp_path, b"12 Example Street\n", name="address")
    result = _send(sender, tmp_path, f"http://127.0.0.1:{bank.port}", token_file)
    assert set(bank.bearers) == {f"Bearer {TOKEN}"}, result.stderr


@pytest.mark.parametrize("sender", [pytest.param("client", marks=needs_client), *WITHOUT_ASKING])
def test_a_token_in_a_banks_folder_goes_nowhere_without_its_address(tmp_path, bank, sender):
    """`banks/<20 hexadecimal digits>` always held the address before the
    token, so one that is gone was lost. No other folder needs it."""
    url = f"http://127.0.0.1:{bank.port}"
    for name, sent in (("banks/0123456789abcdef0123", False), ("banks/0123456789abcdef012", True),
                       ("banks/0123456789abcdef0123/more", True), ("tokens/0123456789abcdef0123", True)):
        folder = tmp_path / name
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        folder.chmod(0o700)
        write_token_file(folder / "claude-code.token", TOKEN)
        result = _send(sender, tmp_path, url, folder / "claude-code.token")
        assert set(bank.bearers) == ({f"Bearer {TOKEN}"} if sent else set()), (name, result.stderr)
        assert sent or bank.requests == [], result.stderr
        assert TOKEN not in result.stdout + result.stderr
        if not sent and sender not in QUIET:
            assert BESIDE in result.stderr and "missing" in result.stderr, result.stderr
            assert "pseudolife-mcp connect" in result.stderr, result.stderr
        bank.requests.clear()


def _after(tmp_path: Path, folder: Path, tools: str, then: str) -> str:
    """A bash start file: each of ``tools`` does ``then`` once it has run
    inside ``folder``. A function finds its tool on every platform."""
    start = tmp_path / "bash-start.sh"
    start.write_bytes("".join(
        f"{tool}() {{\n    {'builtin' if tool == 'read' else 'command'} {tool} \"$@\"\n"
        f"    set -- $?\n    [ ! . -ef '{folder.as_posix()}' ] || {{ {then}; }}\n"
        "    return $1\n}\n" for tool in tools.split()).encode())
    return str(start)


@pytest.mark.parametrize("at_first, after", [("own", "cmp"), ("own", "cat"), ("other", "cmp")])
@pytest.mark.parametrize("sender", BASH)
def test_a_folder_that_turns_while_a_hook_reads_is_never_mixed(tmp_path, bank, sender, at_first, after):
    """Another folder takes the place of the token file's while the hook is
    between its reads. What goes out is the token of the folder that names
    the address in use, or nothing. Windows refuses the exchange itself while
    the hook has the token file open."""
    url = f"http://127.0.0.1:{bank.port}"
    used = tmp_path / "used" / "claude-code.token"
    for folder, names in (("own", url), ("other", ELSEWHERE)):
        place = _folder(used.parent if folder == at_first else tmp_path / "waiting")
        write_token_file(place / used.name, f"token-of-{folder}")
        write_token_file(place / BESIDE, f"{names}\n")
    here, tried = tmp_path.as_posix(), tmp_path / "tried"
    start = _after(tmp_path, used.parent, after, (
        f"if [ ! -e '{here}/tried' ]; then\n"
        f"if command mv '{here}/used' '{here}/gone' 2>/dev/null; then\n"
        f"command mv '{here}/waiting' '{here}/used'; echo moved > '{here}/tried'\n"
        f"else echo refused > '{here}/tried'; fi; fi"))
    result = _send(sender, tmp_path, url, used, BASH_ENV=start)
    assert tried.read_text().strip() == ("refused" if WINDOWS else "moved"), result.stderr
    assert set(bank.bearers) == ({"Bearer token-of-own"} if at_first == "own" else set())


@pytest.mark.parametrize("sender", BASH)
def test_an_address_file_replaced_while_a_hook_reads_counts_only_whole(tmp_path, bank, sender):
    """A damaged file begins with the address in use, and one for another bank
    replaces it after the hook's first look. No part of the two makes a yes."""
    url = f"http://127.0.0.1:{bank.port}"
    other = f"http://127.0.0.2:{bank.port}"
    token_file = _stored(tmp_path, f"{url}\nthe rest of a damaged file\n".encode())
    beside = token_file.with_name(BESIDE)
    write_token_file(tmp_path / "next", f"{other}\n")
    start = _after(tmp_path, token_file.parent, "read cmp wc od cat", (
        f"[ ! -e '{tmp_path.as_posix()}/next' ] || "
        f"command mv '{tmp_path.as_posix()}/next' '{beside.as_posix()}'"))
    result = _send(sender, tmp_path, url, token_file, BASH_ENV=start)
    assert beside.read_text() == f"{other}\n", result.stderr
    assert bank.requests == [], result.stderr


@pytest.mark.skipif(not WINDOWS, reason="POSIX does not keep a folder in place for an open file")
def test_the_powershell_hook_keeps_the_folder_in_place_while_it_reads(tmp_path):
    """Another folder cannot take the place of the token file's between the
    comparison and the reading of the token. Later it can, and then the next
    reading sees that folder's own address."""
    url = "http://127.0.0.1:8765"
    for folder, names in (("used", url), ("waiting", ELSEWHERE)):
        place = _folder(tmp_path / folder)
        write_token_file(place / "t.token", f"token-of-{folder}")
        write_token_file(place / BESIDE, f"{names}\n")
    text = (HOOKS / "lifecycle.ps1").read_text(encoding="utf-8")
    script = tmp_path / "hold.ps1"
    script.write_text("param($here, $url)\n$ErrorActionPreference = 'Stop'\n"
                      + "\n".join(re.findall(r"(?ms)^function .*?^\}", text)) + """
$compare = ${function:Assert-PseudolifeTokenAddress}
function Exchange {
    try { [IO.Directory]::Move("$here/used", "$here/gone") } catch { return 'refused' }
    [IO.Directory]::Move("$here/waiting", "$here/used")
    'moved'
}
function Assert-PseudolifeTokenAddress($File, $TokenFile, $DaemonUrl) {
    & $compare $File $TokenFile $DaemonUrl
    $script:tried = Exchange
}
$token = Get-PseudolifeToken "$here/used/t.token" $url
"$tried $token"
Set-Item function:Assert-PseudolifeTokenAddress $compare
Exchange
try { Get-PseudolifeToken "$here/used/t.token" $url } catch { "$_" }
""", encoding="utf-8")
    result = pwsh_run("-File", script, tmp_path, url,
                      env={**os.environ, "PSEUDOLIFE_SHIM_LAUNCHER": str(tmp_path / "no-client")})
    assert result.stdout.splitlines() == [
        "refused token-of-used", "moved",
        "The configured credential file is stored for another daemon address."], result.stderr


@pytest.mark.skipif(WINDOWS, reason="POSIX links")
@pytest.mark.parametrize("sender", BASH)
def test_a_path_through_a_link_means_what_it_means_to_other_programs(tmp_path, bank, sender):
    """``link/../tok`` is beside the folder the link leads to, not beside the
    link. No address file is needed for this."""
    for folder, token in (("real/tok", "token-there"), ("tok", "token-beside-the-link")):
        write_token_file(_folder(tmp_path / folder) / "t.token", token)
    _folder(tmp_path / "real" / "project")
    link = tmp_path / "link"
    link.symlink_to(tmp_path / "real" / "project", target_is_directory=True)
    _send(sender, tmp_path, f"http://127.0.0.1:{bank.port}", Path("../tok/t.token"),
          cwd=link, PWD=str(link))
    assert set(bank.bearers) == {"Bearer token-there"}


SHARED = ["stop-wake.sh", "coordination-start.sh", "session-start.sh", "session-end.sh",
          "subagent-board.sh"]


def _function(hook: str) -> str:
    text = (HOOKS / hook).read_text(encoding="utf-8")
    match = re.search(r"(?ms)^token_for_address\(\) \(.*?^\)", text)
    assert match, hook
    return match[0]


# ── what a hook decides without the client ─────────────────────────────────

ALONE = [
    (b"http://127.0.0.1:8765\n", "http://127.0.0.1:8765", True),
    (b"http://127.0.0.1:8765", "http://127.0.0.1:8765", True),
    (b"http://127.0.0.1:8765\r\n", "http://127.0.0.1:8765", True),
    (b"http://10.0.0.5:80\n", "http://10.0.0.5", True),
    (b"https://bank1:443\n", "https://bank1", True),
    (b"https://bank.example.com.:443\n", "https://bank.example.com.", True),
    (b"http://10.0.0.5\n", "http://10.0.0.5", False),
    (b"https://bank1\n", "https://bank1", False),
    (b"http://bank:\n", "http://bank:", False),
    (b"http://127.0.0.1:8765\r", "http://127.0.0.1:8765", False),
    (b"http://127.0.0.1:8765\r\r\n", "http://127.0.0.1:8765", False),
    (b"http://127.0.0.1:8765\n\n", "http://127.0.0.1:8765", False),
    (b"http://127.0.0.1:8765\0", "http://127.0.0.1:8765", False),
    (b"http://127.0.0.1:8765\0\n", "http://127.0.0.1:8765", False),
    (b"\nhttp://127.0.0.1:8765\n", "http://127.0.0.1:8765", False),
    (b"http://127.0.0.1:08765\n", "http://127.0.0.1:08765", False),
    (b"http://127.1:8765\n", "http://127.1:8765", False),
    (b"http://010.0.0.5:8765\n", "http://010.0.0.5:8765", False),
    (b"http://10.0.0.05:8765\n", "http://10.0.0.05:8765", False),
    (b"http://127.0.0.1.:8765\n", "http://127.0.0.1.:8765", False),
    (b"http://bank.1:8765\n", "http://bank.1:8765", False),
    (b"http://LOCALHOST:8765\n", "http://LOCALHOST:8765", False),
    (b"http://[0:0::1]:8765\n", "http://[0:0::1]:8765", False),
]


def _alone_files(tmp_path: Path) -> list[Path]:
    files = []
    for number, (beside, _, _) in enumerate(ALONE):
        folder = _folder(tmp_path / f"row-{number}")
        (folder / "t.token").write_bytes(TOKEN.encode())
        (folder / BESIDE).write_bytes(beside)
        files.append(folder / "t.token")
    return files


def test_a_bash_hook_says_yes_alone_only_to_the_stored_spelling(tmp_path):
    files = _alone_files(tmp_path)
    # A file, as the hooks are: Windows drops a backslash of a `-c` argument.
    script = tmp_path / "alone.sh"
    script.write_bytes((_function(SHARED[0]) + '\nwhile [ $# -gt 0 ]; do\n'
        'if [ "$(token_for_address "$1" "$2" 2>/dev/null)" = "$TOKEN" ]; then echo yes; else echo no; fi\n'
        'shift 2\ndone\n').encode())
    pairs = [text for file, (_, url, _) in zip(files, ALONE) for text in (str(file), url)]
    result = subprocess.run([bash_exe(), script, *pairs], capture_output=True, text=True,
                            env={**os.environ, "TOKEN": TOKEN, "HOME": str(tmp_path),
                                 "PSEUDOLIFE_SHIM_LAUNCHER": str(tmp_path / "no-client")},
                            timeout=HOOK_PROCESS_TIMEOUT)
    said = dict(zip([row[:2] for row in ALONE], [line == "yes" for line in result.stdout.split()]))
    assert said == {row[:2]: row[2] for row in ALONE}, result.stderr


def test_the_powershell_hook_says_yes_alone_only_to_the_stored_spelling(tmp_path):
    files = _alone_files(tmp_path)
    text = (HOOKS / "lifecycle.ps1").read_text(encoding="utf-8")
    functions = "\n".join(re.search(rf"(?ms)^function {name}\b.*?^\}}", text)[0]
                          for name in ("Get-NativeClientPath", "Assert-PseudolifeTokenAddress"))
    rows = tmp_path / "rows.json"
    rows.write_text(json.dumps([[str(file), url] for file, (_, url, _) in zip(files, ALONE)]))
    script = tmp_path / "alone.ps1"
    script.write_text("param($rows)\n$ErrorActionPreference = 'Stop'\n" + functions + """
foreach ($row in (Get-Content -LiteralPath $rows -Raw | ConvertFrom-Json)) {
    try { Assert-PseudolifeTokenAddress $row[0] $row[0] $row[1]; 'yes' } catch { 'no' }
}
""", encoding="utf-8")
    result = pwsh_run("-File", script, rows,
                      env={**os.environ, "PSEUDOLIFE_SHIM_LAUNCHER": str(tmp_path / "no-client")})
    said = dict(zip([row[:2] for row in ALONE], [line == "yes" for line in result.stdout.split()]))
    assert said == {row[:2]: row[2] for row in ALONE}, result.stderr


@needs_client
def test_the_client_agrees_with_every_yes_a_hook_says_alone(tmp_path):
    for file, (beside, url, alone) in zip(_alone_files(tmp_path), ALONE):
        result = subprocess.run([str(REAL), "token-address-check", url, str(file)],
                                capture_output=True, text=True, timeout=HOOK_PROCESS_TIMEOUT)
        assert (result.returncode == 0) is alone, (beside, url, result.stdout)


# ── the hooks' shared code ─────────────────────────────────────────────────

def test_every_hook_that_reads_a_token_file_carries_the_same_check():
    for hook in SHARED:
        assert _function(hook) == _function(SHARED[0]), hook
    reading = {path.name for path in HOOKS.glob("*.sh")
               if "Authorization: Bearer" in path.read_text(encoding="utf-8")}
    assert reading == set(SHARED)


@pytest.mark.parametrize("answer, code", [("ok", 0), ("pseudolife-token-address: same", 1), ("", 0)])
def test_only_the_clients_exact_answer_counts(tmp_path, bank, answer, code):
    """A client without this check answers some other way: nothing is sent,
    and the hook says what to do."""
    client = tmp_path / "older-client"
    client.write_bytes(f"#!/bin/sh\necho '{answer}'\nexit {code}\n".encode())
    client.chmod(0o700)
    token_file = _stored(tmp_path, f"http://localhost:{bank.port}\n".encode())
    result = _send("session-end.sh", tmp_path, f"http://LOCALHOST:{bank.port}", token_file, client)
    assert bank.requests == []
    assert "fix: update the native client" in result.stderr, result.stderr


@pytest.mark.parametrize("beside", [None, ELSEWHERE])
@pytest.mark.parametrize("sender", BASH)
def test_a_hook_never_prints_a_password_of_the_address(tmp_path, bank, sender, beside):
    folder = tmp_path / "banks/0123456789abcdef0123"
    folder.mkdir(mode=0o700, parents=True)
    folder.chmod(0o700)
    write_token_file(folder / "claude-code.token", TOKEN)
    if beside:
        write_token_file(folder / BESIDE, f"{beside}\n")
    url = f"http://user:hidden-word@127.0.0.1:{bank.port}"
    result = _send(sender, tmp_path, url, folder / "claude-code.token")
    assert bank.bearers == []
    assert "hidden-word" not in result.stdout + result.stderr, result.stderr
