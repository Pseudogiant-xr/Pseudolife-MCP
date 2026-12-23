"""Every address and board action our own programs call is one the daemon has.

A mistyped address in the Console passed its type check and all its tests
unless a test happened to name that address, and showed up as a page that
cannot load. The daemon's side is read from the tables it answers by, not
from text that merely mentions an address: each Console route family's
``SERVED`` (``routes/console.rs`` proves it against the real router), the
hook ``PATHS``, the sign-in ``ROUTES``, the routes ``http.rs`` answers
before the bearer gate, and the board's ``ACTIONS``.

Tool names in the plugin's commands are checked in test_plugin_packaging.py.
"""
from __future__ import annotations

from pathlib import Path
import re

import pytest

ROOT = Path(__file__).resolve().parent.parent
DAEMON = ROOT / "rust" / "daemon" / "src"

# A string that starts with an address, as each language writes it. A module
# path ("../../lib/api/client") and prose do not start one.
CONSOLE = re.compile(r"""["'`](/api/[\w/-]*)""")
HOOKS = re.compile(r"""\$(?:\w+|\{\w+\})(/api/[\w/-]*)""")
CLIENT = re.compile(r'"(?:\{\w*\})?(/api/[\w/-]*)')
PROGRAMS = {
    "Console": (CONSOLE, ("frontend/src/**/*.ts", "frontend/src/**/*.svelte")),
    "plugin hooks": (HOOKS, ("plugin/hooks/*.sh", "plugin/hooks/*.ps1")),
    "client": (CLIENT, ("rust/shim/src/**/*.rs",)),
}
BOARD_ACTION = re.compile(r'\.post(?:_retry)?\(\s*"([a-z_]+)"')
# The unattended update appends "/register" and the rest to this base.
BASES = {"/api/coordination"}
TEST_FILE = re.compile(r"\.test\.ts$|(?:^|/)tests/|(?:^|[/_])tests\.rs$")
RUST_TEST_MODULE = re.compile(r"^#\[cfg\(test\)\]\n(?:#\[.*\]\n)*mod \w+ \{\n.*?^\}", re.M | re.S)
COMMENT_LINE = re.compile(r"^\s*(?://|#(?!\[)|\*|/\*|<!--).*$", re.M)


def _table(path: str, pattern: str, entry: str) -> set[str]:
    """The entries of one Rust table; a table that moved fails here."""
    found = re.search(pattern, (DAEMON / path).read_text(encoding="utf-8"), re.S)
    assert found, f"{path} no longer declares the table this test reads: {pattern}"
    entries = set(re.findall(entry, found[1]))
    assert entries, f"{path}: the table is empty"
    return entries


def board_actions() -> set[str]:
    return _table("board/dispatch.rs", r"pub const ACTIONS: \[&str; \d+\] = \[(.*?)\];", r'"([a-z_]+)"')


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


def named(pattern: re.Pattern, text: str) -> set[str]:
    return set(pattern.findall(COMMENT_LINE.sub("", RUST_TEST_MODULE.sub("", text))))


def unknown(addresses: set[str], served: set[str]) -> set[str]:
    """Those the daemon does not answer. One ending in "/" is completed at
    run time (``"/api/episode/{path}"``), so it only has to begin a served one."""
    return {a for a in addresses - served - BASES
            if not (a.endswith("/") and any(s.startswith(a) for s in served))}


def _sources(globs: tuple[str, ...]) -> list[Path]:
    return [p for glob in globs for p in sorted(ROOT.glob(glob))
            if not TEST_FILE.search(p.relative_to(ROOT).as_posix())]


@pytest.mark.parametrize("program", PROGRAMS)
def test_every_address_a_program_calls_is_served(program):
    pattern, globs = PROGRAMS[program]
    calls = {p: named(pattern, p.read_text(encoding="utf-8")) for p in _sources(globs)}
    assert any(calls.values()), f"found no address in the {program}: the scan no longer reads it"
    served = daemon_addresses()
    wrong = {p.relative_to(ROOT).as_posix(): sorted(bad) for p, a in calls.items() if (bad := unknown(a, served))}
    assert not wrong, (f"the {program} calls addresses the daemon does not answer: {wrong}. Correct the "
                       "address, or add the route to its table under rust/daemon/src/routes/.")


def test_every_board_action_the_client_sends_exists():
    sent = {p: named(BOARD_ACTION, p.read_text(encoding="utf-8")) for p in _sources(PROGRAMS["client"][1])}
    assert any(sent.values()), "found no board action in the client: the scan no longer reads it"
    wrong = {p.relative_to(ROOT).as_posix(): sorted(bad) for p, a in sent.items() if (bad := a - board_actions())}
    assert not wrong, (f"the client sends board actions the daemon does not know: {wrong}. Correct the action, "
                       "or add it to ACTIONS in rust/daemon/src/board/dispatch.rs.")


@pytest.mark.parametrize("pattern,text", [
    (CONSOLE, 'set: (f) => post<WriteResult>("/api/facts/sett", { ...f }),'),
    (CONSOLE, "path: `/api/facts/sett`, body: {}"),
    (HOOKS, 'curl "${URL}/api/facts/sett?a=1"'),
    (HOOKS, 'Invoke-WebRequest -Uri "$daemonUrl/api/facts/sett$query"'),
    (CLIENT, 'format!("{url}/api/facts/sett?limit=1")'),
    (CLIENT, '#[cfg(test)]\nmod tests {\n    fn x() {}\n}\nconst A: &str = "/api/facts/sett";'),
])
def test_a_mistyped_address_is_reported(pattern, text):
    assert unknown(named(pattern, text), daemon_addresses()) == {"/api/facts/sett"}


@pytest.mark.parametrize("pattern,text", [
    (CONSOLE, 'import { api } from "../../lib/api/client";'),
    (CONSOLE, '  // once "/api/facts/sett"'),
    (CONSOLE, 'path.startsWith("/api/console/")'),
    (CONSOLE, 'get("/api/facts?limit=1")'),
    (HOOKS, '# asks "${URL}/api/facts/sett"'),
    (CLIENT, 'format!("/api/episode/{path}")'),
    (CLIENT, '#[cfg(test)]\nmod tests {\n    const A: &str = "/api/facts/sett";\n}'),
])
def test_what_is_not_a_wrong_address_passes(pattern, text):
    assert unknown(named(pattern, text), daemon_addresses()) == set()
