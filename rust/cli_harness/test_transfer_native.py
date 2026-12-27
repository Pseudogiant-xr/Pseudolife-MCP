"""Native transfer refusals and atomic import on disposable test databases."""
import json
import os
from pathlib import Path
import subprocess
import sys
import zipfile
from contextlib import contextmanager
import socket
import struct
import threading
from urllib.parse import urlsplit

import pytest

from rust.cli_harness.rows import _bank
from rust.harness_support.schema import load_plan

# The schema this client builds, read from the plan, never pinned as a
# literal, so a schema bump cannot leave "current" and "newer" stale.
CURRENT_SCHEMA = load_plan()[0]["schema_version"]


@pytest.fixture
def native(tmp_path):
    binary = os.environ.get("PSEUDOLIFE_RUST_BINARY") or (
        Path(__file__).resolve().parents[1] / "target" / "release" /
        ("pseudolife-stdio.exe" if os.name == "nt" else "pseudolife-stdio"))
    if not Path(binary).is_file():
        pytest.skip("PSEUDOLIFE_RUST_BINARY must name the native client")
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP") if k in os.environ}
    env.update(HOME=str(tmp_path), USERPROFILE=str(tmp_path),
               APPDATA=str(tmp_path / "roaming"), LOCALAPPDATA=str(tmp_path / "local"),
               PSEUDOLIFE_MCP_DAEMON_URL="http://127.0.0.1:9",
               PSEUDOLIFE_MCP_DATABASE_URL="postgresql://nobody@127.0.0.1:9/pl_cf_absent",
               PSEUDOLIFE_RELEASE_CHECK="0", BROWSER="no-browser")

    def run(*args, dsn=None, extra=None, bootstrap=None, wait=True):
        # import refuses a bank that another session is on, and a session the
        # test has closed can still be shown for a moment (#2192). Waiting here
        # covers every test; --force ignores sessions, held ones included.
        name = urlsplit(dsn).path.lstrip("/") if dsn else ""
        if wait and "--force" not in args and _bank.NAMES.owns(name):
            _bank.wait_idle(name)
        child = dict(env)
        if dsn:
            child["PSEUDOLIFE_MCP_DATABASE_URL"] = dsn
        for key, value in (extra or {}).items():
            if value is None:
                child.pop(key, None)
            else:
                child[key] = value
        command = [str(Path(binary).resolve()), *args]
        if bootstrap:
            command = [sys.executable, "-c", bootstrap, *command]
        try:
            result = subprocess.run(command, cwd=tmp_path,
                                    env=child, capture_output=True, timeout=60)
        except subprocess.TimeoutExpired as expired:
            pytest.fail(shown(("none, still running after 60 s",
                               *((stream or b"").decode("utf-8", "replace")
                                 for stream in (expired.stdout, expired.stderr)))), pytrace=False)
        return result.returncode, result.stdout.decode("utf-8"), result.stderr.decode("utf-8")
    return run


def archive(path, manifest=None, members=None):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as out:
        out.writestr("manifest.json", manifest if isinstance(manifest, bytes) else
                     json.dumps(manifest if manifest is not None else {"format_version": 1, "schema_version": CURRENT_SCHEMA}))
        for name, value in (members or {}).items():
            out.writestr(name, value)


def shown(result):
    """The client's whole answer for a failure report."""
    code, stdout, stderr = result
    return f"exit {code}\nstdout: {stdout}\nstderr: {stderr}"


def succeeded(result, report=""):
    code, stdout, stderr = result
    if code != 0 or stderr or report not in stdout:
        pytest.fail(shown(result))


def refused(result, cause):
    code, stdout, stderr = result
    if code != 1 or stdout or "defer" in stderr.lower() or cause not in stderr or " — " not in stderr:
        pytest.fail(f"expected a refusal that names {cause!r}\n{shown(result)}")


@contextmanager
def query_probe(bank, *, cast_error=None):
    """Relay to real test PostgreSQL, probing the schema/data boundary on its session.

    Only simple-query SQL is inspected; authentication frames are never recorded.
    SHOW results inserted before the import's table lock are consumed here, so
    the native client receives exactly the response to its original request.
    """
    address = urlsplit(_bank.url(bank))
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    listener.settimeout(15)
    state = {"settings": [], "cast_injected": False, "errors": [], "answer": None}
    sockets, workers = [listener], []
    pending = [0]

    def read_exact(stream, count):
        data = bytearray()
        while len(data) < count:
            part = stream.recv(count - len(data))
            if not part:
                raise EOFError
            data.extend(part)
        return bytes(data)

    def relay(source, target, frontend):
        try:
            while True:
                kind = read_exact(source, 1)
                length = read_exact(source, 4)
                payload = read_exact(source, struct.unpack("!I", length)[0] - 4)
                if frontend and kind == b"Q":
                    statement = payload[:-1].decode("utf-8")
                    if statement.startswith("SET LOCAL lock_timeout = '5s'; LOCK TABLE"):
                        pending[0] = 2
                        payload = b"SHOW statement_timeout; SHOW lock_timeout; " + payload
                    elif cast_error and statement.startswith("SELECT CAST(") and " AS vector(" in statement:
                        state["cast_injected"] = True
                        payload = ("DO $$BEGIN RAISE EXCEPTION 'fixture cast failure' "
                                   f"USING ERRCODE = '{cast_error}'; END$$;\0").encode()
                    length = struct.pack("!I", len(payload) + 4)
                elif not frontend and pending[0] and kind in (b"T", b"D", b"C"):
                    if kind == b"D":
                        size = struct.unpack("!i", payload[2:6])[0]
                        state["settings"].append(payload[6:6 + size].decode())
                    elif kind == b"C":
                        pending[0] -= 1
                    continue
                target.sendall(kind + length + payload)
        except (EOFError, ConnectionError, OSError):
            pass
        finally:
            try:
                target.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def accept():
        try:
            client, _ = listener.accept()
            backend = socket.create_connection((address.hostname, address.port or 5432), timeout=15)
            sockets.extend((client, backend))
            client.settimeout(60)
            backend.settimeout(60)
            length = read_exact(client, 4)
            backend.sendall(length + read_exact(client, struct.unpack("!I", length)[0] - 4))
            reverse = threading.Thread(target=relay, args=(backend, client, False))
            workers.append(reverse)
            reverse.start()
            relay(client, backend, True)
        except (EOFError, ConnectionError, OSError) as error:
            state["errors"].append(type(error).__name__)

    worker = threading.Thread(target=accept)
    worker.start()
    workers.append(worker)
    credentials = address.netloc.rsplit("@", 1)[0]
    dsn = address._replace(netloc=f"{credentials}@127.0.0.1:{listener.getsockname()[1]}",
                           query="sslmode=disable").geturl()
    try:
        yield dsn, state
    finally:
        for stream in sockets:
            try:
                stream.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            stream.close()
        for thread in workers:
            thread.join(timeout=5)
            assert not thread.is_alive(), "PostgreSQL probe did not stop"
        assert not state["errors"], ("PostgreSQL probe could not establish its connection\n"
                                     + (shown(state["answer"]) if state["answer"] else "no answer"))


@pytest.mark.parametrize("mode", ["export", "import"])
@pytest.mark.parametrize("flag", ["-h", "--help"])
def test_help_is_independent_of_terminal_width(native, mode, flag):
    succeeded(native(mode, flag, extra={"COLUMNS": "120"}), "usage:")


@pytest.mark.parametrize("args,cause", [
    (("export", "--ou", "x.zip"), "--ou"),
    (("export", "--out"), "--out"),
    (("export", "--out", ""), "--out"),
    (("export", "--force"), "--force"),
    (("import",), "archive"),
    (("import", "a.zip", "b.zip"), "b.zip"),
    (("import", "a.zip", "--data-dir"), "--data-dir"),
])
def test_argument_refusals(native, args, cause):
    refused(native(*args), cause)


@pytest.mark.parametrize("args", [
    ("export", "--out=x.zip"), ("export", "--out", "a.zip", "--out", "b.zip"),
    ("export", "--out=./x.zip"), ("export", "--out=-x.zip"),
    ("export", "--data-dir=x", "--out", "x.zip"),
])
def test_valid_argument_and_path_spellings_reach_connection(native, args):
    refused(native(*args), "PostgreSQL connection failed")


def test_dsn_refusal_is_specific_and_does_not_echo_credentials(native):
    result = native("export", extra={"PSEUDOLIFE_MCP_DATABASE_URL": "postgresql://fixture-secret@host/?unknown=1"})
    refused(result, "PSEUDOLIFE_MCP_DATABASE_URL")
    assert "fixture-secret" not in result[2]


@pytest.mark.parametrize("mode", ["export", "import"])
@pytest.mark.parametrize("shape", ["keyword-space", "uri-question", "missing-host", "bad-port", "bad-option"])
def test_malformed_dsn_never_echoes_credential_fragments(native, tmp_path, mode, shape):
    left, right = "CredentialCanaryLeft", "CredentialCanaryRight"
    values = {
        "keyword-space": f"host=127.0.0.1 password={left} {right} dbname=unused",
        "uri-question": f"postgresql://user:{left}?{right}=tail@127.0.0.1/unused",
        "missing-host": f"postgresql://user:{left}{right}@/unused",
        "bad-port": f"postgresql://user:{left}{right}@127.0.0.1:bad/unused",
        "bad-option": f"postgresql://user:{left}{right}@127.0.0.1/unused?connect_timeout={right}",
    }
    archive(tmp_path / "bank.zip")
    args = (mode, "bank.zip") if mode == "import" else (mode, "--out", "out.zip")
    result = native(*args, dsn=values[shape])
    leaked = any(part in result[1] + result[2] for part in (left, right))
    assert not leaked, "credential fragment reached native output (redacted)"
    refused(result, "PSEUDOLIFE_MCP_DATABASE_URL")
    near = f"postgresql://user:{left}%3F{right}@127.0.0.1:9/unused?connect_timeout=1"
    result = native(*args, dsn=near)
    leaked = any(part in result[1] + result[2] for part in (left, right))
    assert not leaked, "credential fragment reached native output (redacted)"
    refused(result, "PostgreSQL connection failed")


@pytest.mark.parametrize("extra", [{"TZ": "UTC"}, {"HOME": None, "LOCALAPPDATA": None},
                                   {"PYTHONINTMAXSTRDIGITS": "0"}])
def test_default_export_ignores_python_only_environment(native, extra):
    refused(native("export", extra=extra), "PostgreSQL connection failed")


def test_native_dsn_options_are_preserved(native):
    refused(native("export", extra={"PSEUDOLIFE_MCP_DATABASE_URL":
            "postgresql://nobody@127.0.0.1:9/pl_cf_absent?options=-c%20timezone%3DUTC"}),
            "unsupported or malformed PostgreSQL DSN option or syntax")
    refused(native("export", extra={"PSEUDOLIFE_MCP_DATABASE_URL":
            "postgresql://nobody@127.0.0.1:9/pl_cf_absent?connect_timeout=1&application_name=transfer-test"}),
            "PostgreSQL connection failed")


@pytest.mark.parametrize("kind,cause", [("directory", "directory"), ("part", ".part"), ("parent", "parent")])
def test_destination_refusals_preserve_files(native, tmp_path, kind, cause):
    if kind == "directory":
        (tmp_path / "bank.zip").mkdir()
    elif kind == "part":
        (tmp_path / "bank.zip.part").write_bytes(b"owned elsewhere")
    else:
        (tmp_path / "parent").write_bytes(b"not a directory")
    target = "parent/bank.zip" if kind == "parent" else "bank.zip"
    before = sorted(str(p.relative_to(tmp_path)) for p in tmp_path.rglob("*"))
    refused(native("export", "--out", target), cause)
    assert sorted(str(p.relative_to(tmp_path)) for p in tmp_path.rglob("*")) == before


@pytest.mark.parametrize("manifest,cause", [
    (b"{", "manifest.json"), (b"[]", "object"), (b"\xff", "UTF-8"),
    (b'{"format_version":[]}', "format_version"),
    (b'{"format_version":1,"embedding_dim":{}}', "embedding_dim"),
    (b'{"format_version":1,"schema_version":"bad"}', "schema_version"),
    (b'{"format_version":1,"x":"\\ud800"}', "surrogate"),
    (b'{"format_version":1,"x":' + b"9" * 4301 + b"}", "4300"),
    (b'{"format_version":1,"x":' + b"[" * 201 + b"0" + b"]" * 201 + b"}", "200"),
], ids=["syntax", "object", "encoding", "format", "dimension", "schema", "surrogate", "integer-limit", "depth-limit"])
def test_manifest_refusals_before_connect(native, tmp_path, manifest, cause):
    archive(tmp_path / "bank.zip", manifest, {"entries.jsonl": ""})
    refused(native("import", "bank.zip"), cause)


@pytest.mark.parametrize("manifest", [b'{"format_version":1}', b'\xef\xbb\xbf{"format_version":1}',
    b'{"format_version":1,"x":"\\ud83d\\ude00"}',
    b'{"format_version":1,"x":' + b"9" * 4300 + b"}",
    b'{"format_version":1,"x":' + b"[" * 199 + b"0" + b"]" * 199 + b"}"])
def test_manifest_utf8_near_miss_reaches_connection(native, tmp_path, manifest):
    archive(tmp_path / "bank.zip", manifest)
    refused(native("import", "./bank.zip", "--force", "--force"), "PostgreSQL connection failed")


@pytest.mark.parametrize("kind,cause", [("missing", "archive"), ("invalid", "ZIP"),
                                       ("duplicate", "duplicate"), ("bzip2", "compression")])
def test_archive_container_refusals(native, tmp_path, kind, cause):
    path = tmp_path / "bank.zip"
    if kind == "invalid":
        path.write_bytes(b"not a ZIP archive")
    elif kind in ("duplicate", "bzip2"):
        with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_BZIP2 if kind == "bzip2" else zipfile.ZIP_STORED) as out:
            out.writestr("manifest.json", '{"format_version":1}')
            if kind == "duplicate":
                out.writestr("manifest.json", '{"format_version":1}')
    refused(native("import", "bank.zip"), cause)


@pytest.mark.parametrize("member,row,cause", [
    ("meta.jsonl", '{"key":"x","value":0,"unknown":1}', "column(s)"),
    ("meta.jsonl", "[]", "object"), ("meta.jsonl", '{"key":1,"value":0}', "meta.key"),
    ("meta.jsonl", '{"key":"x"}', "meta.value"),
    ("meta.jsonl", '{"key":"x\\u0000","value":0}', "U+0000"),
    ("meta.jsonl", '{"key":"x","value":NaN}', "finite"),
    ("relations.jsonl", '{"name":"a","inverse_of":1}', "inverse_of"),
    ("relations.jsonl", '{"inverse_of":"a"}', "relations.name"),
    ("relations.jsonl", '{"name":"a","inverse_of":"b\\u0000"}', "U+0000"),
    ("episodes.jsonl", '{}', "empty"), ("episodes.jsonl", b"\xff", "UTF-8"),
])
def test_archive_values_refused_before_connect(native, tmp_path, member, row, cause):
    archive(tmp_path / "bank.zip", members={member: row})
    refused(native("import", "bank.zip"), cause)


@pytest.fixture
def bank():
    name = _bank.name("pl_cf_native_transfer")
    _bank.create(name)
    try:
        yield name
    finally:
        _bank.drop(name)


@pytest.mark.parametrize("statement,lock", [("0", "0"), ("73s", "17s")])
def test_schema_initialization_restores_session_timeouts(native, tmp_path, bank, statement, lock):
    with _bank.connect(bank) as conn:
        conn.execute(f'ALTER DATABASE "{bank}" SET statement_timeout = \'{statement}\'')
        conn.execute(f'ALTER DATABASE "{bank}" SET lock_timeout = \'{lock}\'')
        conn.commit()
    with _bank.connect(bank) as conn:
        expected = [conn.execute("SHOW " + setting).fetchone()[0]
                    for setting in ("statement_timeout", "lock_timeout")]
    archive(tmp_path / "bank.zip", members={"meta.jsonl": '{"key":"timeout_probe","value":true}'})
    with query_probe(bank) as (dsn, probe):
        result = probe["answer"] = native("import", "bank.zip", dsn=dsn)
    succeeded(result)
    assert probe["settings"] == expected


@pytest.mark.parametrize("state", ["40P01", "57014", "57P01"])
def test_cast_database_failures_do_not_blame_archive(native, tmp_path, bank, state):
    vector = "[" + ",".join(["0"] * 1024) + "]"
    archive(tmp_path / "bank.zip", members={"entries.jsonl": json.dumps(
        {"id": 1, "band": "test", "text": "cast probe", "embedding": vector, "ts": 1})})
    before = _bank.dump(bank)
    with query_probe(bank, cast_error=state) as (dsn, probe):
        result = probe["answer"] = native("import", "bank.zip", dsn=dsn)
    assert probe["cast_injected"], shown(result)
    refused(result, state)
    refused(result, "retry")
    assert "correct the archive fields" not in result[2], shown(result)
    assert _bank.dump(bank) == before


@pytest.mark.parametrize("fresh", [False, True])
def test_mid_load_failure_rolls_back_all_tables_and_schema(native, tmp_path, bank, fresh):
    if fresh:
        _bank.drop(bank)
        _bank.create(bank, schema=False)
    else:
        with _bank.connect(bank) as conn:
            conn.execute("UPDATE meta SET value='54' WHERE key='schema_version'")
            conn.commit()
    # Explicit IDs avoid PostgreSQL's non-transactional nextval side effects.
    row = {"id": 1, "canonical": "duplicate", "display": "duplicate", "created_at": 1}
    archive(tmp_path / "bank.zip", members={
        "meta.jsonl": '{"key":"inserted_before_failure","value":true}',
        "entities.jsonl": json.dumps(row) + "\n" + json.dumps(row)})
    before = _bank.dump(bank)
    result = native("import", "bank.zip", dsn=_bank.url(bank))
    assert result[0] == 1 and "archive rows were not committed" in result[2], shown(result)
    assert _bank.dump(bank) == before


def test_fresh_bank_admission_refusal_leaves_no_schema(native, tmp_path, bank):
    _bank.drop(bank)
    _bank.create(bank, schema=False)
    before = _bank.dump(bank)
    archive(tmp_path / "bank.zip", members={"entries.jsonl": '{"id":1,"embedding":"[1,2]"}'})
    refused(native("import", "bank.zip", dsn=_bank.url(bank)), "entries.embedding")
    assert _bank.dump(bank) == before


def test_nonempty_refusal_precedes_database_value_checks(native, tmp_path, bank):
    with _bank.connect(bank) as conn:
        conn.execute("INSERT INTO episodes (id,title,started_at) VALUES ('kept','existing',1)")
        conn.commit()
    archive(tmp_path / "bank.zip", members={"entries.jsonl": '{"id":1,"embedding":"[1,2]"}'})
    before = _bank.dump(bank)
    refused(native("import", "bank.zip", dsn=_bank.url(bank)), "target bank is not empty")
    assert _bank.dump(bank) == before


@pytest.mark.parametrize("member,row,cause", [
    ("episodes.jsonl", '{"id":"x","started_at":"bad"}', "episodes.started_at"),
    ("entries.jsonl", '{"surprise":1e39}', "entries.surprise"),
    ("entries.jsonl", '{"embedding":"[1,2]"}', "entries.embedding"),
    ("entries.jsonl", '{"surprise":1e-100}', "entries.surprise"),
    ("entities.jsonl", '{"id":9223372036854775808}', "entities.id"),
    ("episodes.jsonl", '{"closed_by_new_start":"yes"}', "episodes.closed_by_new_start"),
])
def test_refusal_rolls_back_schema_and_every_table(native, tmp_path, bank, member, row, cause):
    with _bank.connect(bank) as conn:
        conn.execute("UPDATE meta SET value = '54' WHERE key = 'schema_version'")
        conn.commit()
    before = _bank.dump(bank)
    archive(tmp_path / "bank.zip", members={member: row})
    refused(native("import", "bank.zip", dsn=_bank.url(bank)), cause)
    assert _bank.dump(bank) == before


def test_success_commits_schema_and_data_together(native, tmp_path, bank):
    _bank.drop(bank)
    _bank.create(bank, schema=False)
    archive(tmp_path / "bank.zip", members={"meta.jsonl": '{"key":"native_roundtrip","value":{"ok":true}}'})
    succeeded(native("import", "bank.zip", dsn=_bank.url(bank)), "imported:")
    with _bank.connect(bank) as conn:
        assert conn.execute("SELECT value FROM meta WHERE key='schema_version'").fetchone()[0] == CURRENT_SCHEMA
        assert conn.execute("SELECT value FROM meta WHERE key='native_roundtrip'").fetchone()[0] == {"ok": True}


def _entry(entry_id):
    return {"id": entry_id, "band": "working", "text": f"note {entry_id}", "ts": 1,
            "embedding": "[" + ",".join(["0"] * 1024) + "]"}


def _record(provenance, **extra):
    return {"entity": "deploys", "attribute": "approach", "entity_norm": "deploys",
            "attribute_norm": "approach", "value": "verify live", "status": "current",
            "confidence": 0.8, "provenance": provenance, "asserted_at": 1, "last_confirmed": 1, **extra}


def _decision(record):
    return {"id": 1, "store": "lesson", "entity_norm": "deploys", "attribute_norm": "approach",
            "action": "retire", "record": record, "decided_at": 1}


def _event(entry_id):
    return {"id": 1, "recorded_at": 1, "actor": "a", "actor_norm": "a", "description": "d",
            "description_norm": "d", "src_entry_id": entry_id}


def _next_entry_id(bank):
    """The id the bank gives the next note stored after the import."""
    with _bank.connect(bank) as conn:
        return conn.execute("SELECT nextval('entries_id_seq')").fetchone()[0]


@pytest.mark.parametrize("member,row", [
    pytest.param("lessons", _record(["episode:e", "entry:41", "signal:900"]), id="lesson"),
    pytest.param("lessons", _record(["entry:41"], status="superseded"), id="superseded-lesson"),
    pytest.param("facts", _record(["entry:3", "hand", "entry:41"]), id="fact"),
    pytest.param("chronicle_events", _event(41), id="dated-event"),
    pytest.param("store_decisions", _decision({"lesson": "x", "provenance": ["entry:41"]}),
                 id="retired-lesson"),
    pytest.param("store_decisions", _decision(
        {"_curation_duplicate": {"a": {"provenance": ["entry:2"]}, "b": {"provenance": ["entry:41"]}}}),
        id="folded-duplicate"),
    pytest.param("store_decisions", _decision({"lesson": "x", "source_entry_ids": [2, 41]}),
                 id="lesson-lineage"),
])
def test_an_id_a_record_still_names_is_not_given_to_a_new_note(native, tmp_path, bank, member, row):
    """#2379: note 41 is gone, but the record still names it as its source."""
    archive(tmp_path / "bank.zip", members={
        "entries.jsonl": json.dumps(_entry(5)), f"{member}.jsonl": json.dumps(row)})
    succeeded(native("import", "bank.zip", dsn=_bank.url(bank)), "imported:")
    assert _next_entry_id(bank) == 42


@pytest.mark.parametrize("provenance", [
    ["episode:e", "signal:900", "hand", "unattributed", "sources_forgotten"],
    ["entry:3"],  # below the newest note
    # Text that is not an id the daemon gave out: a sequence moved by the
    # long ones could never number another note.
    ["entry:", "entry:x", "entry:0", "entry:-9", "entry:009", "entry:9 ", " entry:9", "entry:9x",
     "entry:9223372036854775807", "entry:99999999999999999999", "Entry:9", "note entry:9"],
    [9, None, True, 9.5, {"entry": 9}, ["x"]],
    [[["entry:9"]], {"id": "entry:9"}],  # lists in lists: no form the daemon writes
    [], "entry", 9, {"entry": "entry-9"},
])
def test_provenance_without_a_later_id_leaves_the_next_id_as_it_was(native, tmp_path, bank, provenance):
    """The near miss: such an archive imports, and the next note follows the newest one."""
    archive(tmp_path / "bank.zip", members={
        "entries.jsonl": json.dumps(_entry(5)),
        "lessons.jsonl": json.dumps(_record(provenance)),
        "facts.jsonl": json.dumps(_record(provenance)),
        "store_decisions.jsonl": json.dumps(_decision(
            {"provenance": provenance, "source_entry_ids": ["9", None, -9, 10 ** 15, [[9]], 3]})),
        # A number no daemon gave out; taking it would leave no id for another note.
        "chronicle_events.jsonl": json.dumps(_event(2 ** 63 - 1))})
    succeeded(native("import", "bank.zip", dsn=_bank.url(bank)), "imported:")
    assert _next_entry_id(bank) == 6


@pytest.mark.parametrize("member,row", [
    ("meta.jsonl", '{"key":"x","value":null}'),
    ("meta.jsonl", '{"key":"x","value":{"n":1.25,"s":"literal U+0000"}}'),
    ("episodes.jsonl", '{"id":"x","title":"test","started_at":1.25}'),
    ("entities.jsonl", '{"id":1,"canonical":"a","display":"a","created_at":1}'),
    ("episodes.jsonl", '{"id":"x","title":"test","started_at":1,"closed_by_new_start":true}'),
    ("relations.jsonl", '{"name":"inverse_one","description":"test","created_at":1,"inverse_of":null}'),
    ("relations.jsonl", '{"name":"inverse_one","description":"test","created_at":1,"inverse_of":"inverse_two"}\n{"name":"inverse_two","description":"test","created_at":1,"inverse_of":"inverse_one"}'),
])
def test_valid_archive_values_are_not_blocked(native, tmp_path, bank, member, row):
    archive(tmp_path / "bank.zip", members={member: row})
    succeeded(native("import", "bank.zip", dsn=_bank.url(bank)), "imported:")


def test_import_refuses_an_open_session_and_the_runner_waits_for_a_closing_one(
        native, tmp_path, bank, monkeypatch):
    """#2192: the runner's wait is what separates the two. The session closes
    only once the wait has seen it, so without the wait it stays open and the
    second import is refused like the first."""
    archive(tmp_path / "bank.zip")
    _bank.wait_idle(bank)  # the fixture's own session, so that one is counted
    held, seen = _bank.connect(bank), False
    look = _bank._client_sessions

    def close_once_seen(conn, name):
        nonlocal seen
        sessions = look(conn, name)
        if sessions and not held.closed:  # it is open, so it is among them
            seen = True
            held.close()
        return sessions

    try:
        refused(native("import", "bank.zip", dsn=_bank.url(bank), wait=False), "1 other connection(s)")
        monkeypatch.setattr(_bank, "_client_sessions", close_once_seen)
        succeeded(native("import", "bank.zip", dsn=_bank.url(bank)), "imported:")
    finally:
        held.close()
    assert seen


def test_a_session_that_never_closes_is_described_not_waited_out(bank):
    _bank.wait_idle(bank)  # the fixture's own session
    with _bank.connect(bank) as conn:
        conn.execute("SET application_name = 'forgotten'")
        with pytest.raises(RuntimeError) as failure:
            _bank.wait_idle(bank, limit=0.2)
    text = str(failure.value)
    assert "1 client session(s) still open after 0.2 s" in text
    assert "application_name='forgotten' state=idle in transaction age=" in text
    leaked = any(private in text for private in (*_bank._login(), _bank._host_port()))
    assert not leaked, "the test database's address reached the message (redacted)"


@pytest.mark.parametrize("sql,cause", [
    ("UPDATE meta SET value='54' WHERE key='schema_version'", "schema_version"),
    ("CREATE TABLE unclassified (id int)", "unclassified"),
    ("ALTER TABLE episodes ADD COLUMN unhandled bytea", "episodes.unhandled"),
    ("DROP TABLE reference_chunks CASCADE", "reference_chunks"),
])
def test_export_schema_refusals_leave_no_files(native, tmp_path, bank, sql, cause):
    with _bank.connect(bank) as conn:
        conn.execute(sql)
        conn.commit()
    before = _bank.dump(bank)
    refused(native("export", "--out", "new/bank.zip", dsn=_bank.url(bank)), cause)
    assert not (tmp_path / "new").exists()
    assert _bank.dump(bank) == before


@pytest.mark.parametrize("stamp,cause,fix", [
    (str(CURRENT_SCHEMA + 1), "newer than this client", "pseudolife-mcp update"),
    ("54", "older than this client", "upgrade the bank"),
    (None, "missing or not understood", "restore the bank"),
    ('"invalid"', "missing or not understood", "restore the bank"),
])
def test_export_schema_refusal_identifies_which_side_is_behind(native, tmp_path, bank, stamp, cause, fix):
    with _bank.connect(bank) as conn:
        if stamp is None:
            conn.execute("DELETE FROM meta WHERE key='schema_version'")
        else:
            conn.execute("UPDATE meta SET value=%s::jsonb WHERE key='schema_version'", (stamp,))
        conn.commit()
    result = native("export", "--out", "bank.zip", dsn=_bank.url(bank))
    refused(result, cause)
    refused(result, fix)
    assert not (tmp_path / "bank.zip").exists()
    with _bank.connect(bank) as conn:
        conn.execute("INSERT INTO meta (key,value) VALUES ('schema_version',%s::jsonb) "
                     "ON CONFLICT (key) DO UPDATE SET value=excluded.value", (str(CURRENT_SCHEMA),))
        conn.commit()
    succeeded(native("export", "--out", "bank.zip", dsn=_bank.url(bank)))


@pytest.mark.parametrize("timestamp", ["infinity", "-infinity", "12000-01-01 00:00:00+00", "2026-01-01 00:00:00+00"])
def test_export_native_timestamps_ignore_session_rendering(native, tmp_path, bank, timestamp):
    with _bank.connect(bank) as conn:
        conn.execute("INSERT INTO chronicle_events (occurred_at,recorded_at,actor,actor_norm,description,description_norm) VALUES (%s,1,'a','a','test','test')", (timestamp,))
        conn.execute('ALTER DATABASE "' + bank + '" SET timezone = \'America/New_York\'')
        conn.execute('ALTER DATABASE "' + bank + '" SET datestyle = \'SQL, DMY\'')
        conn.commit()
    succeeded(native("export", "--out", "./bank.zip", dsn=_bank.url(bank)))
    with zipfile.ZipFile(tmp_path / "bank.zip") as source:
        row = json.loads(source.read("chronicle_events.jsonl"))
    assert row["occurred_at"].startswith(timestamp.split(" ")[0])


@pytest.mark.parametrize("timestamp", ["infinity", "12000-01-01 00:00:00+00"])
def test_import_extended_timestamps_ignore_session_rendering(native, tmp_path, bank, timestamp):
    with _bank.connect(bank) as conn:
        conn.execute(f'ALTER DATABASE "{bank}" SET timezone = \'America/New_York\'')
        conn.execute(f'ALTER DATABASE "{bank}" SET datestyle = \'SQL, DMY\'')
        conn.commit()
    row = dict(id=1, occurred_at=timestamp, recorded_at=1, actor="a", actor_norm="a",
               description="test", description_norm="test")
    archive(tmp_path / "bank.zip", members={"chronicle_events.jsonl": json.dumps(row)})
    succeeded(native("import", "bank.zip", dsn=_bank.url(bank)))
    with _bank.connect(bank) as conn:
        assert conn.execute("SELECT occurred_at = %s::timestamptz FROM chronicle_events", (timestamp,)).fetchone()[0]


def test_export_json_limit_refusal_and_near_miss(native, tmp_path, bank):
    for depth, works in [(201, False), (199, True)]:
        with _bank.connect(bank) as conn:
            conn.execute("INSERT INTO meta (key,value) VALUES ('deep',%s::jsonb) ON CONFLICT(key) DO UPDATE SET value=excluded.value", ("[" * depth + "0" + "]" * depth,))
            conn.commit()
        result = native("export", "--out", "bank.zip", dsn=_bank.url(bank))
        if works:
            succeeded(result)
        else:
            refused(result, "meta.value")
            refused(result, "200")
            assert not (tmp_path / "bank.zip").exists()


def test_export_query_refusal_names_sqlstate_and_near_miss(native, tmp_path, bank):
    with _bank.connect(bank) as conn:
        conn.execute("REVOKE SELECT ON episodes FROM CURRENT_USER")
        conn.commit()
    refused(native("export", "--out", "bank.zip", dsn=_bank.url(bank)), "42501")
    assert not (tmp_path / "bank.zip").exists()
    with _bank.connect(bank) as conn:
        conn.execute("GRANT SELECT ON episodes TO CURRENT_USER")
        conn.commit()
    succeeded(native("export", "--out", "bank.zip", dsn=_bank.url(bank)))


def test_non_utf8_server_refused_and_utf8_near_miss(native, tmp_path, bank):
    _bank.drop(bank)
    with _bank._admin() as conn:
        conn.execute(f'CREATE DATABASE "{bank}" TEMPLATE template0 '
                     "ENCODING 'SQL_ASCII' LC_COLLATE 'C' LC_CTYPE 'C'")
        conn.execute(f'ALTER DATABASE "{bank}" SET client_encoding TO \'UTF8\'')
    archive(tmp_path / "bank.zip")
    for args in [("export", "--out", "out.zip"), ("import", "bank.zip")]:
        refused(native(*args, dsn=_bank.url(bank)), "server_encoding")
    _bank.drop(bank)
    _bank.create(bank)
    succeeded(native("import", "bank.zip", dsn=_bank.url(bank)))


@pytest.mark.parametrize("kind,cause", [("encrypted", "encrypted"), ("checksum", "decompress")])
def test_archive_integrity_refusals(native, tmp_path, kind, cause):
    path = tmp_path / "bank.zip"
    archive(path)
    blob = bytearray(path.read_bytes())
    central = blob.index(b"PK\x01\x02")
    if kind == "encrypted":
        blob[6] |= 1
        blob[central + 8] |= 1
    else:
        blob[central + 16] ^= 1
    path.write_bytes(blob)
    refused(native("import", "bank.zip"), cause)


if os.name != "nt":
    def test_nonunicode_arguments_and_dsn_refused(native):
        refused(native("import", b"\xff.zip"), "Unicode")
        refused(native("export", extra={"PSEUDOLIFE_MCP_DATABASE_URL": b"\xff"}), "Unicode")

    def test_deleted_cwd_requires_explicit_destination(native, tmp_path):
        (tmp_path / "gone").mkdir()
        bootstrap = "import os,sys; os.chdir('gone'); os.rmdir('../gone'); os.execv(sys.argv[1],sys.argv[1:])"
        refused(native("export", bootstrap=bootstrap), "current directory")
        (tmp_path / "gone").mkdir()
        refused(native("export", "--out", str(tmp_path / "bank.zip"), bootstrap=bootstrap), "PostgreSQL connection failed")


def test_nonempty_refusal_preserves_missing_schema_stamps(native, tmp_path, bank):
    with _bank.connect(bank) as conn:
        conn.execute("DELETE FROM meta WHERE key='schema_version'")
        conn.execute("INSERT INTO episodes (id,title,started_at) VALUES ('kept','existing',1)")
        conn.commit()
    before = _bank.dump(bank)
    archive(tmp_path / "bank.zip")
    refused(native("import", "bank.zip", dsn=_bank.url(bank)), "not empty")
    assert _bank.dump(bank) == before


def test_import_schema_lock_failure_rolls_back_and_near_miss(native, tmp_path, bank):
    archive(tmp_path / "bank.zip")
    before = _bank.dump(bank)
    with _bank.connect(bank) as conn:
        conn.execute("LOCK TABLE episodes IN ACCESS SHARE MODE")
        result = native("import", "bank.zip", "--force", dsn=_bank.url(bank))
        refused(result, "55P03")
        refused(result, "stop competing database work and retry")
        conn.rollback()
    assert _bank.dump(bank) == before
    succeeded(native("import", "bank.zip", dsn=_bank.url(bank)))


def test_ci_provisions_database_before_native_transfer_tests():
    import yaml
    workflow = Path(__file__).resolve().parents[2] / ".github/workflows/rust.yml"
    steps = yaml.safe_load(workflow.read_text(encoding="utf-8"))["jobs"]["parity-checks"]["steps"]
    setup = next(i for i, step in enumerate(steps)
                 if step.get("name") == "Prepare disposable PostgreSQL for CLI lease row")
    selected = [i for i, step in enumerate(steps)
                if "pytest" in step.get("run", "") and "test_transfer_native.py" in step["run"]]
    assert len(selected) == 1
    assert selected[0] > setup
    assert steps[selected[0]]["if"] == "matrix.suite == 'cli'"
    assert "Resolve-Path" in steps[selected[0]]["run"]


@pytest.mark.parametrize("invalid_last", [False, True])
def test_cast_batches_and_float4_near_miss(native, tmp_path, bank, invalid_last):
    vector = "[" + ",".join(["0"] * 1024) + "]"
    rows = [{"id": n + 1, "band": "test", "text": "cast batch", "embedding": vector,
             "surprise": 1.25, "ts": 1} for n in range(101)]
    if invalid_last:
        rows[-1]["embedding"] = "[1,2]"
    archive(tmp_path / "bank.zip", members={"entries.jsonl": "\n".join(map(json.dumps, rows))})
    before = _bank.dump(bank)
    result = native("import", "bank.zip", dsn=_bank.url(bank))
    if invalid_last:
        refused(result, "entries.embedding")
        assert _bank.dump(bank) == before
    else:
        succeeded(result)
        with _bank.connect(bank) as conn:
            assert conn.execute("SELECT count(*) FROM entries").fetchone()[0] == 101
