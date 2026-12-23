"""Every address and board action our own programs call is one the daemon has.

A mistyped address in the Console passed all its tests unless a test named
that address, and showed up as a page that cannot load. The daemon's side is
read from the tables it admits requests by, not from text that merely mentions
an address: each Console route family's ``SERVED`` (``routes/console.rs``
proves it against the real router), the hook ``PATHS``, the sign-in
``ROUTES``, the routes ``http.rs`` answers before the bearer gate, and the
board's ``ACTIONS``. What a handler then does is for the daemon's own tests.

Tool names in the plugin's commands are checked in test_plugin_packaging.py.
"""
from __future__ import annotations

from functools import cache
from pathlib import Path
import re

import pytest

ROOT = Path(__file__).resolve().parent.parent
DAEMON = ROOT / "rust" / "daemon" / "src"

# Strings are matched first and kept, so "//" or "#" inside one is no comment.
CODE = re.compile(r'''"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`|//[^\n]*|/\*.*?\*/|<!--.*?-->''', re.S)
SHELL = re.compile(r'''"(?:\\.|[^"\\\n])*"|'[^'\n]*'|<#.*?#>|(?<!\S)#[^\n]*''', re.S)
COMMENT = ("//", "/*", "<!--", "#", "<#")
# A string that starts with an address, as each language writes it, up to its
# query or its end. A module path ("../../lib/api/client") does not start one.
# `open`: the rest is added at run time, or the string is only a prefix test.
END = r'''(?P<address>/api/[^"'`?#\s${\\]*)(?P<open>\$|\{|["'`]\s*\+)?'''
CONSOLE = re.compile(r'''(?P<prefix>startsWith\()?["'`]''' + END)
HOOKS = re.compile(r'''\$(?:\w+|\{\w+\})''' + END)
CLIENT = re.compile(r'''"(?:\{\w*\})?''' + END)
PROGRAMS = {
    "Console": (CODE, CONSOLE, ("frontend/src/**/*.ts", "frontend/src/**/*.svelte")),
    "plugin hooks": (SHELL, HOOKS, ("plugin/hooks/*.sh", "plugin/hooks/*.ps1")),
    "client": (CODE, CLIENT, ("rust/shim/src/**/*.rs",)),
}
# The unattended update appends "/register" and "/agents" to this base.
BASES = {"client": {"/api/coordination"}}
# The client names a board action as the first plain word it passes to one of
# its three request helpers, or appends it to that base.
BOARD_FILE = re.compile(r"/api/coordination(?:/\{action\})?\"")
BOARD_ACTION = re.compile(r'''\b(?:request|post|post_retry)\([^";{}]*"([a-z_]+)"|"\{endpoint\}/([a-z_]+)"''')
TEST_FILE = re.compile(r"\.test\.ts$|(?:^|/)tests/|(?:^|[/_])tests\.rs$")
RUST_TEST_MODULE = re.compile(r"^#\[cfg\(test\)\]\n(?:#\[.*\]\n)*mod \w+ \{\n.*?^\}", re.M | re.S)


def _table(path: str, pattern: str, entry: str) -> set[str]:
    """The entries of one Rust table; a table that moved fails here."""
    found = re.search(pattern, (DAEMON / path).read_text(encoding="utf-8"), re.S)
    assert found, f"{path} no longer declares the table this test reads: {pattern}"
    entries = set(re.findall(entry, found[1]))
    assert entries, f"{path}: the table is empty"
    return entries


@cache
def board_actions() -> set[str]:
    return _table("board/dispatch.rs", r"pub const ACTIONS: \[&str; \d+\] = \[(.*?)\];", r'"([a-z_]+)"')


@cache
def daemon_addresses() -> set[str]:
    addresses = _table("routes/hook.rs", r"const PATHS: \[&str; \d+\] = \[(.*?)\];", r'"(/api/[^"]+)"')
    addresses |= _table("routes/signin.rs", r"const ROUTES: \[\(&str, &str\); \d+\] = \[(.*?)\];",
                        r'\("(/api/[^"]+)",')
    # Pair and the two sign-in routes are answered before the bearer gate.
    addresses |= _table("http.rs", r"(.*)", r'if path == "(/api/[^"]+)" \{\s*return crate::routes::')
    for family in ("board", "cli", "episodes", "graph", "maintainer", "read", "writes"):
        addresses |= _table(f"routes/{family}.rs", r"const SERVED: &\[\(&str, &str\)\] =\s*&\[(.*?)\];",
                            r'"(/api/[^"]+)"')
    return addresses | {f"/api/coordination/{action}" for action in board_actions()}


def code_of(tokens: re.Pattern, text: str) -> str:
    """`text` without its comments and its inline Rust test modules."""
    return tokens.sub(lambda m: "" if m[0].startswith(COMMENT) else m[0], RUST_TEST_MODULE.sub("", text))


def wrong_addresses(program: str, text: str) -> tuple[int, set[str]]:
    """How many addresses `text` names, and those the daemon does not have.
    An open one ending in "/" only has to begin an address the daemon has."""
    tokens, pattern, _ = PROGRAMS[program]
    known = daemon_addresses()
    calls = {(m["address"], bool(m["open"] or m.groupdict().get("prefix"))) for m in pattern.finditer(code_of(tokens, text))}
    return len(calls), {address for address, is_open in calls
                        if address not in known | BASES.get(program, set())
                        and not (is_open and address.endswith("/") and any(k.startswith(address) for k in known))}


def board_calls(text: str) -> set[str]:
    code = code_of(CODE, text)
    return {a or b for a, b in BOARD_ACTION.findall(code)} if BOARD_FILE.search(code) else set()


def _sources(program: str) -> dict[str, str]:
    return {name: p.read_text(encoding="utf-8") for glob in PROGRAMS[program][2] for p in sorted(ROOT.glob(glob))
            if not TEST_FILE.search(name := p.relative_to(ROOT).as_posix())}


@pytest.mark.parametrize("program", PROGRAMS)
def test_every_address_a_program_calls_is_the_daemons(program):
    found = {name: wrong_addresses(program, text) for name, text in _sources(program).items()}
    assert sum(count for count, _ in found.values()), f"found no address in the {program}: the scan no longer reads it"
    wrong = {name: sorted(bad) for name, (_, bad) in found.items() if bad}
    assert not wrong, (f"the {program} calls addresses the daemon does not have: {wrong}. Correct the "
                       "address, or add the route to its table under rust/daemon/src/routes/.")


def test_every_board_action_the_client_sends_exists():
    sent = {name: board_calls(text) for name, text in _sources("client").items()}
    # One file each: the adapter, the lease commands, the doctor and the update.
    assert len([name for name, actions in sent.items() if actions]) >= 4, "the scan no longer reads the board calls"
    wrong = {name: sorted(bad) for name, actions in sent.items() if (bad := actions - board_actions())}
    assert not wrong, (f"the client sends board actions the daemon does not know: {wrong}. Correct the action, "
                       "or add it to ACTIONS in rust/daemon/src/board/dispatch.rs.")


@pytest.mark.parametrize("program,text,wrong", [
    ("Console", 'set: (f) => post<WriteResult>("/api/facts/sett", { ...f }),', "/api/facts/sett"),
    ("Console", "path: `/api/facts/sett`, body: {}", "/api/facts/sett"),
    ("Console", 'get<Facts>("/api/facts/", { limit })', "/api/facts/"),
    ("Console", 'get<Facts>("/api/facts.", { limit })', "/api/facts."),
    ("Console", "get(`/api/fact/${id}`)", "/api/fact/"),
    ("Console", 'const site = "https://example.com"; get("/api/facts/sett")', "/api/facts/sett"),
    ("plugin hooks", 'curl "${URL}/api/hook/woken?agent=$A"', "/api/hook/woken"),
    ("plugin hooks", 'Invoke-WebRequest -Uri "$daemonUrl/api/hook/woken$query"', "/api/hook/woken"),
    ("client", 'format!("{url}/api/fact?limit=1")', "/api/fact"),
    ("client", 'format!("/api/episodic/{path}")', "/api/episodic/"),
    ("client", '#[cfg(test)]\nmod tests {\n    fn x() {}\n}\nconst A: &str = "/api/fact";', "/api/fact"),
])
def test_a_mistyped_address_is_reported(program, text, wrong):
    assert wrong_addresses(program, text)[1] == {wrong}


@pytest.mark.parametrize("program,text", [
    ("Console", 'import { api } from "../../lib/api/client";'),
    ("Console", 'get("/api/facts"); // formerly "/api/facts-list"'),
    ("Console", '/* once\n   "/api/facts-list" */ get("/api/facts")'),
    ("Console", '<!-- "/api/facts-list" -->'),
    ("Console", 'path.startsWith("/api/console/")'),
    ("Console", 'get("/api/facts?limit=1")'),
    ("plugin hooks", 'curl "${URL}/api/hook/woke"  # was "${URL}/api/hook/woken"'),
    ("client", 'format!("/api/episode/{path}")'),
    ("client", 'format!("/api/hook/session-start{launcher}")'),
    ("client", '#[cfg(test)]\nmod tests {\n    const A: &str = "/api/fact";\n}'),
])
def test_what_is_not_a_wrong_address_passes(program, text):
    assert wrong_addresses(program, text)[1] == set()


@pytest.mark.parametrize("text,sent", [
    ('format!("{}/api/coordination/{action}", u); self.post_retry("heartbeet", &body)', {"heartbeet"}),
    ('format!("{}/api/coordination/{action}", u); request(\n    &http,\n    &config,\n    "regitser",', {"regitser"}),
    ('format!("{u}/api/coordination/{action}"); post(&client, url, &a.b(), &s, "akc", json!({}))', {"akc"}),
    ('let endpoint = format!("{}/api/coordination", u); format!("{endpoint}/regitser")', {"regitser"}),
    ('format!("{}/api/coordination/{action}", u); request(&http, action, json!({"limit": 1}))', set()),
    ('mcp.request("initialize", params)', set()),   # no board call in this file
])
def test_every_form_of_a_board_call_is_read(text, sent):
    assert board_calls(text) == sent
