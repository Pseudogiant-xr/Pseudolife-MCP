"""No PostgreSQL password in a pytest failure report, whoever owns the frame.

pytest's long traceback renders every frame's arguments, and ``--showlocals``
its locals. psycopg's ``Connection.connect`` rebinds its ``conninfo`` argument
to the keyword DSN it built and holds a ``params`` dict, so ANY connect
failure that escapes into a test (``pg_conn`` setup, an in-process
``PostgresStorage``) printed ``password=<value>`` in clear text — seen in
local full-suite logs on 2026-09-25. ``RedactedUrl`` and the ``from None``
re-raises only cover frames the tests own; tests/report_redaction.py scrubs
the report itself.

The end-to-end check runs a nested pytest session over a real failing
connect (a local listener that accepts and hangs up, so psycopg fails at once)
with a synthetic password, once with the redaction plugin and once without.
The run without it must leak on every channel, or the guard proves nothing.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import quote

import pytest

from tests import pg_defaults, report_redaction

pytest.importorskip("psycopg")

ROOT = Path(__file__).resolve().parent.parent
# Synthetic values: never a real credential. SECRET is registered nowhere, so
# only the credential-shape patterns can catch it; REGISTERED is handed to the
# nested run as PSEUDOLIFE_TEST_PG_PASSWORD and appears only in a plain local,
# so only the known-password layer can catch it.
SECRET = "Synthetic-Leak-7Qz"
REGISTERED = "Registered-Only-4Kp"

_CHILD_FILES = {
    "pytest.ini": "[pytest]\n",
    "leakhelp.py": '''\
import os
import socket
import threading

SECRET = os.environ["LEAK_SECRET"]
_server = socket.create_server(("127.0.0.1", 0))
PORT = _server.getsockname()[1]


def _hang_up():
    while True:
        try:
            conn, _ = _server.accept()
        except OSError:
            return
        conn.close()


threading.Thread(target=_hang_up, daemon=True).start()


def keyword_dsn():
    return (f"host=127.0.0.1 port={PORT} password={SECRET} dbname=leak "
            "connect_timeout=3")
''',
    "test_connect_leaks.py": '''\
import os

import psycopg
import pytest

from leakhelp import PORT, SECRET


def test_keyword_dsn():
    psycopg.connect(f"host=127.0.0.1 port={PORT} user=pseudolife "
                    f"password={SECRET} dbname=leak connect_timeout=3")


def test_uri_dsn():
    psycopg.connect(f"postgresql://pseudolife:{SECRET}@127.0.0.1:{PORT}/leak"
                    "?connect_timeout=3")


def test_keyword_arguments():
    psycopg.connect(host="127.0.0.1", port=PORT, user="pseudolife",
                    password=SECRET, dbname="leak", connect_timeout=3)


@pytest.fixture
def conn():
    dsn = f"postgresql://pseudolife:{SECRET}@127.0.0.1:{PORT}/leak"
    with psycopg.connect(dsn, connect_timeout=3) as c:
        yield c


def test_fixture_setup(conn):
    pass


def test_skip_reason():
    pytest.skip(f"no server at postgresql://pseudolife:{SECRET}@127.0.0.1:{PORT}/leak")


def test_registered_password_in_plain_local():
    pw = os.environ["PSEUDOLIFE_TEST_PG_PASSWORD"]
    assert pw == "something else"
''',
    # --showlocals renders a collection error's module globals, so the value
    # is not bound to a bare module-level name here: no text layer can know
    # an unregistered value under an uninformative name (report_redaction's
    # docstring states the limit).
    "test_collect_leak.py": '''\
import psycopg

import leakhelp

psycopg.connect(leakhelp.keyword_dsn())
''',
}

# Report section header -> the synthetic value that section leaks without
# the plugin. Frame-argument channels (test call, fixture setup, collection)
# plus the rendered-local channel.
_SECTIONS = {
    "ERROR collecting test_collect_leak.py": SECRET,
    "ERROR at setup of test_fixture_setup": SECRET,
    "test_keyword_dsn": SECRET,
    "test_uri_dsn": SECRET,
    "test_keyword_arguments": SECRET,
    "test_registered_password_in_plain_local": REGISTERED,
}
_PSYCOPG_FRAME_SECTIONS = [name for name, value in _SECTIONS.items()
                           if value == SECRET]
_HEADER = re.compile(r"^_{3,} (.+?) _{3,}$", re.MULTILINE)


_LOUDEST = ("-rA", "-vv", "--showlocals", "--tb=long")


def _nested(root: Path, files: dict[str, str], *args: str, **extra: str):
    for name, text in files.items():
        (root / name).write_text(text, encoding="utf-8")
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("PYTEST_")
           and key not in ("PGPASSWORD", "PSEUDOLIFE_TEST_DATABASE_URL",
                           "PSEUDOLIFE_BENCH_ADMIN_URL",
                           "PSEUDOLIFE_MCP_DATABASE_URL")}
    env.update(PYTHONPATH=os.pathsep.join(filter(None, (str(ROOT), env.get("PYTHONPATH")))),
               LEAK_SECRET=SECRET, PSEUDOLIFE_TEST_PG_PASSWORD=REGISTERED)
    env.update(extra)
    return subprocess.run([sys.executable, "-m", "pytest", "-p", "no:cacheprovider",
                           "--color=no", *args], cwd=root, env=env, capture_output=True,
                          text=True, encoding="utf-8", errors="replace", timeout=180)


def _run_nested(root: Path, *, redact: bool) -> str:
    # The loudest settings: long frames with arguments, locals, untruncated
    # reprs, every outcome in the summary, and collection errors kept.
    plugin = ("-p", "tests.report_redaction") if redact else ()
    proc = _nested(root, _CHILD_FILES, *_LOUDEST, "--continue-on-collection-errors", *plugin)
    return proc.stdout + proc.stderr


def _sections(output: str) -> dict[str, str]:
    heads = list(_HEADER.finditer(output))
    return {head.group(1): output[head.end():nxt.start() if nxt else len(output)]
            for head, nxt in zip(heads, heads[1:] + [None])}


@pytest.fixture(scope="module")
def nested_reports(tmp_path_factory) -> dict[bool, str]:
    return {redact: _run_nested(tmp_path_factory.mktemp(f"redact-{redact}"),
                                redact=redact)
            for redact in (False, True)}


def test_without_the_plugin_every_channel_leaks(nested_reports):
    """The control: if these did not leak, the guard below would be
    decoration. Asserted as booleans so a failure here does not itself
    print a report full of synthetic values."""
    output = nested_reports[False]
    sections = _sections(output)
    leaking = {name: value in sections.get(name, "")
               for name, value in _SECTIONS.items()}
    assert leaking == dict.fromkeys(_SECTIONS, True)
    skip_lines = [line for line in output.splitlines()
                  if line.startswith("SKIPPED")]
    assert [SECRET in line for line in skip_lines] == [True]


def test_with_the_plugin_no_channel_leaks(nested_reports):
    output = nested_reports[True]
    assert SECRET not in output
    assert REGISTERED not in output
    # Not vacuous: every channel rendered, with psycopg's own frame and its
    # credential-bearing arguments still in the report, only masked. The
    # names are psycopg's locals in Connection.connect (3.3) — pinned on
    # purpose, since that frame is the leak; a psycopg refactor that renames
    # them turns this red and wants a fresh look, not a silent pass.
    sections = _sections(output)
    assert sorted(name for name in _SECTIONS if name in sections) == sorted(_SECTIONS)
    for name in _PSYCOPG_FRAME_SECTIONS:
        body = sections[name]
        assert "conninfo = " in body and "params = " in body, name
        assert "password=***" in body and "'password': '***'" in body, name
    # Counted one by one: pytest puts "N warnings" between them, and the
    # child loads whatever plugins are installed.
    for count in ("4 failed", "1 skipped", "2 errors"):
        assert re.search(rf"\b{count}\b", output), count


def test_conftest_registers_the_report_hooks(request):
    """The nested run loads the plugin with -p; this session gets it from
    tests/conftest.py, which is what protects the real suite."""
    hook = request.config.pluginmanager.hook
    for name in ("pytest_runtest_makereport", "pytest_make_collect_report"):
        functions = [impl.function for impl in getattr(hook, name).get_hookimpls()]
        assert getattr(report_redaction, name) in functions, name


# -- the text layer ----------------------------------------------------------

@pytest.mark.parametrize("text", [
    f"user=u password={SECRET} host=h",
    f"'user=u password={SECRET}'",
    f"password='{SECRET} two' host=h",
    f"postgresql://u:{SECRET}@h:5433/db",
    f"postgres://:{SECRET}@h/db",
    f"postgresql://u@h/db?sslmode=require&password={SECRET}",
    f"{{'host': 'h', 'password': '{SECRET}', 'port': 5433}}",
    f" 'password': '{SECRET}',",
    f'{{"PGPASSWORD": "{SECRET}"}}',
    f"password   = '{SECRET}'",
    f"POSTGRES_PASSWORD={SECRET}",
])
def test_credential_shapes_are_masked_without_knowing_the_value(text):
    assert SECRET not in report_redaction.redact_text(text, frozenset())


@pytest.mark.parametrize("text", [
    "password = default_password(env, env_file)",
    "postgresql://u:***@h:5433/db",
    "connection to server at \"127.0.0.1\", port 5433 failed",
])
def test_text_without_a_credential_is_left_alone(text):
    assert report_redaction.redact_text(text, frozenset()) == text


def test_known_passwords_are_masked_in_any_position():
    secret = "pa@ss'wd\\x"
    text = (f"pw = {secret!r}; url-encoded {quote(secret, safe='')}; "
            f"bare {secret}")
    redacted = report_redaction.redact_text(text, frozenset({secret}))
    assert "pa@ss" not in redacted and "pa%40ss" not in redacted


def test_known_passwords_come_from_every_place_a_run_reads_them(tmp_path):
    env_file = tmp_path / ".env"
    env_file.write_text("POSTGRES_PASSWORD=from-env-file\n", encoding="utf-8")
    environ = {
        "PSEUDOLIFE_TEST_PG_PASSWORD": "from-test-var",
        "PGPASSWORD": "from-libpq-var",
        "PSEUDOLIFE_TEST_DATABASE_URL": "postgresql://u:from-test-dsn@h/db",
        "PSEUDOLIFE_BENCH_ADMIN_URL": "host=h password=from-bench-dsn",
        "PSEUDOLIFE_MCP_DATABASE_URL": "postgresql://u:from%40daemon@h/db",
        "PSEUDOLIFE_TEST_LOGIN_ADMIN_URL": "postgresql://u:from-login-admin@h/postgres",
        # Not this machine's own test login file, if it has one.
        pg_defaults.LOGIN_FILE_ENV: str(tmp_path / "no-test-login.env"),
    }
    assert report_redaction.known_passwords(environ, env_file) == {
        "from-env-file", "from-test-var", "from-libpq-var", "from-test-dsn",
        "from-bench-dsn", "from@daemon", "from-login-admin"}


def test_the_test_login_files_password_is_a_known_password(tmp_path):
    login = tmp_path / "test-pg.env"
    login.write_text("PSEUDOLIFE_TEST_PG_USER=pseudolife_test\n"
                     "PSEUDOLIFE_TEST_PG_PASSWORD=from-login-file\n", encoding="utf-8")
    environ = {pg_defaults.LOGIN_FILE_ENV: str(login)}
    assert report_redaction.known_passwords(environ, tmp_path / "absent") == {
        "from-login-file"}


def test_the_published_defaults_are_not_known_passwords(tmp_path):
    """The compose default is also the role and package name, and
    ``postgres`` is CONTRIBUTING.md's and pg0's: masking either everywhere
    would turn storage/postgres.py into ***.py and hide nothing."""
    env_file = tmp_path / ".env"
    env_file.write_text("POSTGRES_PASSWORD=$UNSUPPORTED\n", encoding="utf-8")
    environ = {"PSEUDOLIFE_TEST_PG_PASSWORD": pg_defaults.COMPOSE_DEFAULT_PASSWORD,
               "PGPASSWORD": "postgres",
               "PSEUDOLIFE_TEST_DATABASE_URL": "not a dsn = = =",
               pg_defaults.LOGIN_FILE_ENV: str(tmp_path / "no-test-login.env")}
    assert report_redaction.known_passwords(environ, env_file) == frozenset()


def test_an_unclosed_quote_before_backslashes_does_not_stall_the_report():
    """Overlapping escape alternatives backtracked exponentially here: 0.2 s
    at 10 path segments, x16 per two more (2026-09-25). The hook runs on
    every failing report, so that was a suite hang with no output.

    At 13 segments the backtracking form takes about 14 s and the fixed one
    well under a millisecond, so a 2 s bound separates them by an order of
    magnitude each way; a runner stall cannot reach it, as it could 0.5 s."""
    import time

    path = "D:\\cache\\x" * 13
    for text in (f"log: password='{path}", f"password = '{path}",
                 "a." * 32_000):
        started = time.perf_counter()
        report_redaction.redact_text(text, frozenset())
        assert time.perf_counter() - started < 2.0, text[:30]


def test_a_repr_doubled_escape_does_not_end_the_value_early():
    """libpq writes ``'it\\'s'``; repr doubles the backslash. The escape
    must not be read as the closing quote, leaving the tail visible."""
    text = repr("user=u password='it\\'sTAIL' host=h")
    assert "TAIL" not in report_redaction.redact_text(text, frozenset())


def test_an_unrecognised_report_shape_is_flattened_and_masked():
    """A plugin may hand pytest its own repr object; the walk only trusts
    pytest's classes, so anything else becomes masked text rather than
    passing through unread."""
    class _ForeignRepr:
        def toterminal(self, tw):  # pragma: no cover - never rendered here
            tw.line(str(self))

        def __str__(self):
            return f"connect failed: password={SECRET}"

    class _Report:
        longrepr = _ForeignRepr()
        sections = [("Captured log call", f"dsn postgresql://u:{SECRET}@h/db")]

    report = _Report()
    report_redaction.redact_report(report)
    assert isinstance(report.longrepr, str)
    assert SECRET not in report.longrepr and "connect failed" in report.longrepr
    assert SECRET not in report.sections[0][1]


# -- a password that pytest shortened, wrapped or coloured first ---------------

# Shaped like the one `test-login create` makes (43 characters) and like a long
# override. Invented, as every login here: a failure below prints no real one.
LONG_LIVED = "Qx7vLr2Zt9KmWb4NcYp8HsDf3GjUe6RaTo1BiVn5MkE"
OVERRIDE = "".join(f"{at:03d}Zq" for at in range(52))

_CUT_FILES = {
    "pytest.ini": "[pytest]\n",
    # The control: the plugin without the layer that knows pieces.
    "whole_only.py": """\
from tests import report_redaction

report_redaction._mask_pieces = lambda text, secrets: text
""",
    "test_cuts.py": """\
import os
import subprocess
from urllib.parse import urlsplit

import pytest

PASSWORD = os.environ["PSEUDOLIFE_TEST_PG_PASSWORD"]


def url():
    return f"postgresql://pseudolife_test:{PASSWORD}@127.0.0.1:9/pl_cf_x"


@pytest.mark.parametrize("padding", [*range(0, 260, 7), *range(260, 700, 17)])
def test_answer(padding):
    pad = "." * padding
    answer = f"some {pad} {url()} {pad}"
    nested = {"answers": [(1, "", answer)]}
    assert answer == "x"


def test_client_that_cannot_start(tmp_path):
    client = tmp_path / "client"
    client.write_text("not a program")
    subprocess.run([str(client)], env={**os.environ, "DSN": url()})


def test_start_of_it():
    start = PASSWORD[:20]
    assert start == "x"


def test_parts_of_the_url():
    address = urlsplit(url())
    credentials = address.netloc.rsplit("@", 1)[0]
    assert address is None
""",
}


def _longest_piece(secret: str, text: str) -> int:
    size = 0
    while size < len(secret) and any(
            secret[at:at + size + 1] in text for at in range(len(secret) - size)):
        size += 1
    return size


@pytest.mark.parametrize("loud", [("--showlocals",), _LOUDEST], ids=["locals", "loudest"])
@pytest.mark.parametrize("secret", [LONG_LIVED, OVERRIDE], ids=["generated", "override"])
def test_no_piece_of_a_password_survives_a_shortened_value(tmp_path, secret, loud):
    def longest(name: str, *plugins: str) -> tuple[int, str]:
        root = tmp_path / name
        root.mkdir()
        proc = _nested(root, _CUT_FILES, *loud, "-p", "tests.report_redaction", *plugins,
                       PSEUDOLIFE_TEST_PG_PASSWORD=secret)
        assert proc.returncode == 1
        return _longest_piece(secret, proc.stdout + proc.stderr), proc.stdout

    without, _ = longest("whole", "-p", "whole_only")
    assert without >= report_redaction.PIECE, "the control shows no piece: this test proves nothing"
    size, output = longest("pieces")
    assert size < report_redaction.PIECE
    # Not vacuous: every report is there, with the text beside the password.
    assert re.search(r"\b67 failed\b", output)
    output = re.sub(" +", " ", output)
    assert re.search(r"answer = \(?'some ", output) and "start = '***'" in output


def test_a_run_is_masked_from_eight_characters_on():
    """Every cut of the password, in the middle of a text, at its end, in the
    other case and with a colour code inside."""
    secrets = frozenset({LONG_LIVED})
    for start in range(len(LONG_LIVED)):
        for stop in range(start + 1, len(LONG_LIVED) + 1):
            cut = LONG_LIVED[start:stop]
            middle = len(cut) // 2
            shown = cut if len(cut) < 8 else "***"
            assert report_redaction.redact_text(f"a {cut}...", secrets) == f"a {shown}..."
            assert report_redaction.redact_text(cut, secrets) == shown
            if shown == "***":
                assert report_redaction.redact_text(f"a {cut.lower()} b", secrets) == "a *** b"
                coloured = f"\x1b[33m{cut[:middle]}\x1b[39;49;00m{cut[middle:]}\x1b[0m b"
                assert report_redaction.redact_text(coloured, secrets) == "\x1b[33m***\x1b[0m b"


@pytest.mark.parametrize("word", ["pseudolife", "pseudolife_test", "postgres", "localhost",
                                  "127.0.0.1", "password"])
def test_ordinary_words_of_a_login_stay_readable(word):
    """A password made around a word that paths and messages are full of."""
    text = ("pseudolife_memory/storage/postgres.py:12: connection to server at \"localhost\" "
            "(127.0.0.1), port 5433 failed: password authentication failed for user "
            "\"pseudolife_test\", database \"pseudolife_test_ab12\", postgresql 17")
    for secret in (f"{word}-Dev7", f"Dev7-{word}", f"{word}-Qx7vLr2Zt9KmWb4N"):
        secrets = frozenset({secret})
        assert report_redaction.redact_text(text, secrets) == text
        assert report_redaction.redact_text(f"pw {secret} end", secrets) == "pw *** end"
    assert report_redaction.redact_text("cut ...r2Zt9KmWb4N", secrets) == "cut ...***"


def test_only_the_password_of_a_login_is_a_known_secret(tmp_path):
    environ = {"PSEUDOLIFE_TEST_DATABASE_URL":
               f"postgresql://some_long_role:{LONG_LIVED}@some-long-host.example.com:5433/some_long_name",
               pg_defaults.LOGIN_FILE_ENV: str(tmp_path / "no-test-login.env")}
    secrets = report_redaction.known_passwords(environ, tmp_path / "absent")
    assert secrets == {LONG_LIVED}
    text = "some_long_role on some-long-host.example.com, port 5433, some_long_name"
    assert report_redaction.redact_text(text, secrets) == text


def test_a_password_shorter_than_a_piece_is_masked_only_whole():
    secrets = frozenset({"Kp4zQ"})
    assert report_redaction.redact_text("pw = 'Kp4zQ'; cut 'Kp4z...'", secrets) == (
        "pw = '***'; cut 'Kp4z...'")


# -- the masking itself fails ---------------------------------------------------

_BROKEN_FILES = {
    "pytest.ini": "[pytest]\n",
    "broken.py": """\
from tests import report_redaction


def _broken(text, secrets):
    raise RuntimeError(text)


report_redaction.redact_text = _broken
""",
    "test_outcomes.py": """\
import os

import pytest

PASSWORD = os.environ["PSEUDOLIFE_TEST_PG_PASSWORD"]


@pytest.fixture
def broken_setup():
    raise ValueError(PASSWORD)


def test_passes():
    print("captured", PASSWORD)


def test_fails():
    print("captured", PASSWORD)
    assert PASSWORD == "x"


def test_errors(broken_setup):
    pass


def test_skips():
    pytest.skip(f"no server for {PASSWORD}")


@pytest.mark.xfail(strict=True)
def test_should_have_failed():
    print("captured", PASSWORD)


def test_after():
    pass
""",
    "test_not_collected.py": "import os\n\nraise ValueError(os.environ['PSEUDOLIFE_TEST_PG_PASSWORD'])\n",
}


def test_a_masking_that_fails_changes_no_outcome_and_shows_no_secret(tmp_path):
    """An exception out of the hook ends the session, and a skip whose report
    is not three parts ends its summary. Without the text a test still has
    its outcome, and the run its exit code."""
    def outcomes(name: str, *plugins: str) -> tuple[int, list[str], str]:
        root = tmp_path / name
        root.mkdir()
        proc = _nested(root, _BROKEN_FILES, "-rA", "--continue-on-collection-errors", *plugins)
        output = proc.stdout + proc.stderr
        lines = [re.sub(" - .*", "", line) for line in output.splitlines()
                 if re.match(r"(PASSED|FAILED|ERROR|SKIPPED) ", line)]
        return proc.returncode, sorted(re.sub(r"(SKIPPED .*:\d+): .*", r"\1", line) for line in lines), output

    code, plain, output = outcomes("plain")
    assert REGISTERED in output, "the control shows no secret: this test proves nothing"
    assert (code, len(plain)) == (1, 7)
    broken_code, broken, output = outcomes("broken", "-p", "tests.report_redaction", "-p", "broken")
    assert (broken_code, broken) == (code, plain)
    assert REGISTERED not in output and "INTERNALERROR" not in output
    assert "<failure report withheld: masking it failed with RuntimeError>" in output
    assert "<captured output withheld: masking it failed with RuntimeError>" in output
