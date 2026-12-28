"""Mask PostgreSQL passwords in every pytest report this process produces.

pytest renders each traceback frame's arguments (and, under
``--showlocals``, its locals). psycopg's own ``Connection.connect`` rebinds
its ``conninfo`` argument to the keyword DSN it built and keeps a ``params``
dict, so any connect failure that escapes into a test — ``pg_conn`` setup,
an in-process ``PostgresStorage`` — printed ``password=<value>`` in clear
text (local full-suite logs, 2026-09-25). ``RedactedUrl`` and the
``from None`` re-raises in tests/pg_defaults.py only reach frames the tests
own; this plugin works on the report instead, so it does not matter whose
frame held the value.

Two layers, both applied to every string in the report:

* the passwords this run knows (``ops/.env``, the test login file, the
  test/libpq password variables, the DSN variables), masked wherever they
  appear, and any PIECE characters in a row of one, because pytest shortens
  and wraps long values before a report reaches this module;
* credential shapes — URI userinfo, ``password=``, ``'password': '...'`` and
  ``password = '...'`` — masked whatever the value, for a DSN whose password
  the run was never told.

Out of reach of both: a password the run was never told, held under a name
that does not say what it is (``pw = '...'`` under ``--showlocals``). A real
credential used that way belongs in ``PSEUDOLIFE_TEST_PG_PASSWORD`` or the
DSN variables, where the first layer finds it.

Also out of reach, whatever the password: colour codes written with colons
(``ESC[38:2:...m``) that cut it into pieces shorter than PIECE; the path of a
skipped test when the masking itself fails, which is handed on as it is for
pytest's summary; and the reason text of an xfail marker, which pytest keeps
outside the two parts of a report that are read here.

The report keeps its structure (colours, crash line, short summary). A
report shape this module does not recognise is flattened to masked text
rather than passed through unread. Registered by tests/conftest.py; the
nested-run guard in tests/test_report_redaction.py loads it with ``-p``.
"""
from __future__ import annotations

import functools
import os
import re
from urllib.parse import quote

import pytest

from tests.pg_defaults import (
    COMPOSE_DEFAULT_PASSWORD, TEST_LOGIN_ROLE, env_file_password, login_file_credentials,
    login_file_path,
)

MASK = "***"
_PASSWORD_ENV = ("PSEUDOLIFE_TEST_PG_PASSWORD", "PGPASSWORD")
_DSN_ENV = ("PSEUDOLIFE_TEST_DATABASE_URL", "PSEUDOLIFE_BENCH_ADMIN_URL",
            "PSEUDOLIFE_MCP_DATABASE_URL", "PSEUDOLIFE_TEST_LOGIN_ADMIN_URL")
# Published defaults, never masked by value: the compose stack's (also the
# role and package name) and the stock ``postgres`` (CONTRIBUTING.md's test
# URL, pg0's default for the lite CI lane). Masking either everywhere turns
# ``pseudolife_memory/storage/postgres.py`` into ``***.py`` and hides nothing;
# the shape patterns still mask them inside a DSN.
_PUBLIC_DEFAULTS = frozenset({COMPOSE_DEFAULT_PASSWORD, "postgres"})

# A run of this many characters of a password is masked; up to 7 at the edge of
# a cut stay. Of a login only the password is secret: its role, host, port and
# database name are ordinary words that paths and messages are full of, and
# are never masked by value. A password shorter than this is masked only where
# it stands whole. One that contains an ordinary word keeps that word readable:
# _ORDINARY does not count towards the run, or a password such as
# "pseudolife-dev" would black out ``pseudolife_memory/...`` in every report.
# Any other word in it is masked wherever it appears, since hiding comes first.
PIECE = 8
_ORDINARY = tuple(sorted(_PUBLIC_DEFAULTS | {
    TEST_LOGIN_ROLE, "postgresql", "localhost", "127.0.0.1", "password"}, key=len, reverse=True))
_COLOUR = re.compile(r"\x1b\[[0-9;]*m")  # pytest colours an assertion before the hook runs
_LOWER = {upper: upper + 32 for upper in range(ord("A"), ord("Z") + 1)}  # keeps every offset

# Every character of a quoted value has exactly ONE way to match (a doubled
# backslash plus the escaped character, a backslash plus a non-backslash, or
# a plain character): overlapping alternatives backtrack exponentially on an
# unclosed quote followed by backslashes — a Windows path after
# ``password='`` took 0.2 s at 10 segments, x16 per two more (2026-09-25).
# scheme://user:<password>@ — the value may not hold a raw '@' or whitespace.
# The scheme is bounded so a long [a-z0-9+.-] run is not rescanned from
# every start (16k chars of "a." took 0.4 s unbounded).
_URI_USERINFO = re.compile(
    r"(?i)\b([a-z][a-z0-9+.\-]{0,30}://[^\s:/@'\"]*:)[^\s@'\"]*@")
# password=<value> as libpq and URI queries spell it, unquoted: everything
# up to whitespace or a quote. A quoted value is _QUOTED's.
_KEYWORD = re.compile(r"(?i)\b(\w*password=)[^\s'\"]+")
# A quoted value assigned or mapped to a password-named key: libpq's
# ``password='a b'``, ``password = '...'`` (rendered argument or local),
# ``'password': '...'``. Repr-doubled escapes (``'it\\'s'``) stay inside.
_QUOTED = re.compile(
    r"(?i)\b(\w*password['\"]?\s*[=:]\s*)(['\"])"
    r"(?:\\\\.|\\[^\\\n]|(?!\2)[^\\\n])*\2")


def _dsn_password(dsn: str) -> str | None:
    try:
        from psycopg.conninfo import conninfo_to_dict

        return conninfo_to_dict(dsn).get("password")
    except Exception:  # noqa: BLE001 - a bad DSN leaves the shape layer
        return None


def known_passwords(environ=None, env_file=None) -> frozenset[str]:
    """Every PostgreSQL password this run could have been handed, less the
    published defaults (``_PUBLIC_DEFAULTS``)."""
    environ = os.environ if environ is None else environ
    try:
        found = {env_file_password(env_file)}
    except ValueError:  # unsupported env-file syntax; the run refuses it too
        found = set()
    try:  # the test login file (`pseudolife-mcp test-login create`)
        login = login_file_credentials(login_file_path(environ))
    except ValueError:
        login = None
    if login:
        found.add(login[1])
    found.update(environ.get(name) for name in _PASSWORD_ENV)
    found.update(_dsn_password(environ[name]) for name in _DSN_ENV
                 if environ.get(name))
    return frozenset(value for value in found
                     if value and value not in _PUBLIC_DEFAULTS)


@functools.lru_cache(maxsize=8)
def _spellings(secrets: frozenset[str]) -> tuple[str, ...]:
    """Each secret as a report can show it: raw, percent-encoded, repr-escaped."""
    forms = set()
    for secret in secrets:
        forms.update((secret, quote(secret, safe=""), quote(secret),
                      repr(secret)[1:-1]))
    return tuple(sorted(forms, key=len, reverse=True))


@functools.lru_cache(maxsize=8)
def _pieces(secrets: frozenset[str]) -> frozenset[str]:
    return frozenset(form[at:at + PIECE].translate(_LOWER) for form in _spellings(secrets)
                     for at in range(len(form) - PIECE + 1))


def _mask_pieces(text: str, secrets: frozenset[str]) -> str:
    """Mask every run of PIECE or more characters of a secret, in either case
    and through colour codes, unless ordinary words make up the run."""
    plain = _COLOUR.sub("", text).translate(_LOWER)
    starts = []
    for piece in _pieces(secrets):
        at = plain.find(piece)
        while at >= 0:
            starts.append(at)
            at = plain.find(piece, at + 1)
    if not starts:
        return text
    runs: list[list[int]] = []
    for at in sorted(starts):
        if runs and at <= runs[-1][1]:
            runs[-1][1] = at + PIECE
        else:
            runs.append([at, at + PIECE])
    codes = [at for code in _COLOUR.finditer(text) for at in range(*code.span())]
    shown = sorted(set(range(len(text))).difference(codes)) if codes else range(len(text))
    out, done = [], 0
    for start, stop in runs:
        rest = plain[start:stop]
        for word in _ORDINARY:
            rest = rest.replace(word, "")
        if len(rest) >= PIECE:
            out += text[done:shown[start]], MASK
            done = shown[stop - 1] + 1
    return "".join(out) + text[done:]


def redact_text(text: str, secrets: frozenset[str]) -> str:
    for form in _spellings(secrets):
        text = text.replace(form, MASK)
    text = _mask_pieces(text, secrets)
    text = _URI_USERINFO.sub(rf"\g<1>{MASK}@", text)
    text = _KEYWORD.sub(rf"\g<1>{MASK}", text)
    return _QUOTED.sub(rf"\g<1>\g<2>{MASK}\g<2>", text)


# Snapshotted once, at import: tests/conftest.py imports this module before
# it pops the daemon DSN, and before any test monkeypatches a variable. The
# values it sets later (the seeded bench admin URL) carry the same ops/.env
# password, so a per-report re-read would add a file read to every report
# and nothing else. An xdist worker starts after the controller's pop, so
# its snapshot lacks the daemon DSN — as does its whole process, so nothing
# in it can connect with that value.
_STARTUP_SECRETS = known_passwords()


def _redact(value, secrets: frozenset[str]):
    """Mask every string in pytest's repr tree, in place where it can.

    Only pytest's own repr classes are walked; any other object raises, and
    the caller flattens the whole report to masked text instead."""
    if isinstance(value, str):
        return redact_text(value, secrets)
    if value is None or isinstance(value, (bool, int, float)):
        return value
    if isinstance(value, list):
        value[:] = [_redact(item, secrets) for item in value]
        return value
    if isinstance(value, tuple):  # a skip's (path, lineno, reason); chain links
        return tuple(_redact(item, secrets) for item in value)
    if type(value).__module__.startswith("_pytest.") and hasattr(value, "__dict__"):
        for name, item in vars(value).items():
            object.__setattr__(value, name, _redact(item, secrets))
        return value
    raise TypeError(f"unrecognised report value: {type(value).__name__}")


def _withheld(what: str, error: Exception) -> str:
    return f"<{what} withheld: masking it failed with {type(error).__name__}>"


def redact_report(report, secrets: frozenset[str] | None = None) -> None:
    """Mask ``report``'s text and nothing else: its outcome is never touched,
    and if the masking itself fails the text is withheld and says so, because
    an exception out of the hook would end the whole session."""
    secrets = _STARTUP_SECRETS if secrets is None else secrets
    longrepr = getattr(report, "longrepr", None)
    sections = getattr(report, "sections", None)
    if longrepr is None and not sections:
        return  # a passing test with no captured output: nothing to render
    try:
        report.longrepr = _redact(longrepr, secrets)
    except Exception:  # noqa: BLE001 - never let an unread shape through
        try:
            text = redact_text(str(longrepr), secrets)
        except Exception as error:  # noqa: BLE001
            text = _withheld("failure report", error)
        # pytest's summary takes a skip's (path, line, reason) apart.
        skip = isinstance(longrepr, tuple) and len(longrepr) == 3
        report.longrepr = (*longrepr[:2], text) if skip else text
    if sections:
        try:
            report.sections = [tuple(redact_text(str(part), secrets) for part in section)
                               for section in sections]
        except Exception as error:  # noqa: BLE001
            report.sections = [("Captured output", _withheld("captured output", error))]


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    redact_report(outcome.get_result())


@pytest.hookimpl(hookwrapper=True)
def pytest_make_collect_report(collector):
    outcome = yield
    redact_report(outcome.get_result())
