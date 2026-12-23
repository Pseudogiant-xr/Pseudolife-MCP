"""Every address the Console and the plugin's hooks call is one the daemon has.

A mistyped address in the Console passed all its tests unless a test named
that address, and showed up as a page that cannot load. The daemon's side is
read from its tables, not from text that merely mentions an address: the hook
``PATHS`` and the sign-in ``ROUTES`` it admits requests by, the routes
``http.rs`` answers before the bearer gate, and each Console route family's
``SERVED``, a list that a test in ``routes/console.rs`` holds to the real
router. What a handler then does is for the daemon's own tests.

The Rust client is left out: telling its calls from its test modules and from
other strings with patterns failed in three reviews. Tool names in the
plugin's commands are checked in test_plugin_packaging.py.
"""
from __future__ import annotations

from functools import cache
from pathlib import Path
import re

import pytest

ROOT = Path(__file__).resolve().parent.parent
DAEMON = ROOT / "rust" / "daemon" / "src"

# Strings are matched first and kept, so "//" or "#" inside one is no comment.
SCRIPT = re.compile(r'''"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`|//[^\n]*|/\*.*?\*/|<!--.*?-->''', re.S)
SHELL = re.compile(r'''"(?:\\.|[^"\\\n])*"|'[^'\n]*'|<#.*?#>|(?<!\S)#[^\n]*''', re.S)
COMMENT = ("//", "/*", "<!--", "#", "<#")
# A string that starts with an address, up to its query or its end. A module
# path ("../../lib/api/client") does not start one. `open`: the rest is added
# at run time; `prefix`: the string is only a prefix test.
ADDRESS = r'''(?P<address>/api/[^"'`?#\s$\\]*)(?P<open>\$|["'`]\s*\+)?'''
PROGRAMS = {
    "Console": (SCRIPT, re.compile(r'''(?P<prefix>startsWith\()?["'`]''' + ADDRESS),
                ("frontend/src/**/*.ts", "frontend/src/**/*.svelte")),
    "plugin hooks": (SHELL, re.compile(r'''(?P<prefix>)\$(?:\w+|\{\w+\})''' + ADDRESS),
                     ("plugin/hooks/*.sh", "plugin/hooks/*.ps1")),
}


def _table(path: str, table: str, entry: str) -> set[str]:
    """The entries of one Rust table; a table that moved fails here."""
    found = re.search(table, (DAEMON / path).read_text(encoding="utf-8"), re.S)
    assert found, f"{path} no longer declares the table this test reads: {table}"
    entries = set(re.findall(entry, re.sub(r"//[^\n]*", "", found[1])))
    assert entries, f"{path}: the table is empty"
    return entries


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
    return addresses


def calls(program: str, text: str) -> list[tuple[str, bool]]:
    """Each address `text` names outside comments, and whether it is complete."""
    tokens, address, _ = PROGRAMS[program]
    code = tokens.sub(lambda m: "" if m[0].startswith(COMMENT) else m[0], text)
    return [(m["address"], not (m["open"] or m["prefix"])) for m in address.finditer(code)]


def wrong(program: str, text: str) -> set[str]:
    """Those the daemon does not have. One that is not complete and stops
    after "/" only has to begin an address the daemon has."""
    known = daemon_addresses()
    return {a for a, complete in calls(program, text) if a not in known
            and (complete or not a.endswith("/") or not any(k.startswith(a) for k in known))}


@pytest.mark.parametrize("program", PROGRAMS)
def test_every_address_a_program_calls_is_the_daemons(program):
    texts = {p.relative_to(ROOT).as_posix(): p.read_text(encoding="utf-8")
             for glob in PROGRAMS[program][2] for p in ROOT.glob(glob) if not p.name.endswith(".test.ts")}
    assert any(calls(program, text) for text in texts.values()), f"found no address in the {program}"
    bad = {name: sorted(found) for name, text in sorted(texts.items()) if (found := wrong(program, text))}
    assert not bad, (f"the {program} calls addresses the daemon does not have: {bad}. Correct the "
                     "address, or add the route to its table under rust/daemon/src/routes/.")


@pytest.mark.parametrize("program,text,address", [
    ("Console", 'set: (f) => post<WriteResult>("/api/facts/sett", { ...f }),', "/api/facts/sett"),
    ("Console", "path: `/api/facts/sett`, body: {}", "/api/facts/sett"),
    ("Console", 'get<Facts>("/api/facts/", { limit })', "/api/facts/"),
    ("Console", 'get<Facts>("/api/facts.", { limit })', "/api/facts."),
    ("Console", "get(`/api/fact/${id}`)", "/api/fact/"),
    ("Console", "get(`/api/fact${query}`)", "/api/fact"),
    ("Console", 'const site = "https://example.com"; get("/api/facts/sett")', "/api/facts/sett"),
    ("plugin hooks", 'curl "${URL}/api/hook/woken?agent=$A"', "/api/hook/woken"),
    ("plugin hooks", 'Invoke-WebRequest -Uri "$daemonUrl/api/hook/woken$query"', "/api/hook/woken"),
    ("plugin hooks", 'Invoke-WebRequest -Uri "$daemonUrl/api/hook/session-$query"', "/api/hook/session-"),
])
def test_a_mistyped_address_is_reported(program, text, address):
    assert wrong(program, text) == {address}


@pytest.mark.parametrize("program,text", [
    ("Console", 'import { api } from "../../lib/api/client";'),
    ("Console", 'get("/api/facts"); // formerly "/api/facts-list"'),
    ("Console", '/* once\n   "/api/facts-list" */ get("/api/facts")'),
    ("Console", '<!-- "/api/facts-list" -->'),
    ("Console", 'path.startsWith("/api/console/")'),
    ("Console", 'get("/api/facts?limit=1")'),
    ("Console", "get(`/api/graph/${kind}`)"),
    ("Console", 'get("/api/graph/" + kind)'),
    ("plugin hooks", 'curl "${URL}/api/hook/woke"  # was "${URL}/api/hook/woken"'),
    ("plugin hooks", 'curl "${URL}/api/hook/session-start${QS}"'),
])
def test_what_is_not_a_wrong_address_passes(program, text):
    assert wrong(program, text) == set()
