"""Transport and config invariants without an installed daemon, and the one
host command that decides against another window, on a disposable bank.

Every test runs the native client and compares with literals.
"""
from __future__ import annotations

import base64
import json
import subprocess
import time

import pytest



def _native():
    import os
    candidate = os.environ.get("R1_PAIR_CANDIDATE") or os.environ.get("PSEUDOLIFE_RUST_BINARY")
    if not candidate:
        pytest.skip("R1_PAIR_CANDIDATE is required for the native arm")
    return candidate


def _native_env(tmp_path):
    import os
    env = {k: v for k, v in os.environ.items() if not k.startswith("PSEUDOLIFE_")}
    env.update(HOME=str(tmp_path), USERPROFILE=str(tmp_path), LOCALAPPDATA=str(tmp_path),
               XDG_DATA_HOME=str(tmp_path), PATH=str(tmp_path / "empty-bin"),
               PSEUDOLIFE_MCP_CONFIG=str(tmp_path / "config.yaml"),
               PSEUDOLIFE_MCP_DATA_DIR=str(tmp_path / "data"))
    return env


@pytest.mark.parametrize("text", [
    "other: !!timestamp 2026-01-02\n",
    "other: 2026-1-2T01:02:03Z\n",
    "other: !!binary SGVsbG8=\n",
    "other: !!set {one: null, two: null}\n",
    "other: !!omap [{one: 1}, {two: 2}]\n",
    "other: !!pairs [{one: 1}, {one: 2}]\n",
    "other: !!seq [1, 2]\n",
    "other: !!map {one: 1}\n",
    "other: {17: kept, true: kept}\n",
    "other: {2026-01-02: one, 2026-01-03: two}\n",
    "other: {!!timestamp 2026-01-02: one, !!timestamp 2026-01-03: two}\n",
    "other: {!!binary b25l: one, !!binary dHdv: two}\n",
    "other: {null: null-key, 2026-01-02: date-key, '2026-01-02': string-key}\n",
    'other: {"\\0maintainer-scalar:timestamp:2026-01-02": literal, 2026-01-02: date}\n',
    "defaults: &defaults {rp_id: ignored.invalid, origin: https://ignored.invalid}\n",
])
def test_native_host_state_reads_safe_yaml_without_rewriting(tmp_path, text):
    # The frozen Python _state() read every one of these texts as the plain
    # maintainer section, with no problem (captured from it at 6ca817d70 on
    # Windows and Linux).
    path = tmp_path / "config.yaml"
    original = text + ("coordination: !!map\n  maintainer: !!map\n"
                       "    rp_id: localhost\n    origin: http://localhost:8765\n")
    path.write_text(original, encoding="utf-8")
    result = subprocess.run([_native(), "maintainer", "setup", "--host-state"],
                            env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    state = json.loads(result.stdout)
    assert (state["rp_id"], state["origin"], state["problem"]) == (
        "localhost", "http://localhost:8765", None)
    assert path.read_text(encoding="utf-8") == original
    assert list(tmp_path.iterdir()) == [path]


@pytest.mark.parametrize("text,expected", [
    pytest.param(
        "defaults: &base {rp_id: localhost, origin: http://localhost:8765}\n"
        "coordination: {maintainer: {<<: *base}}\n",
        ("localhost", "http://localhost:8765", None),
        id="single-merge",
    ),
    pytest.param(
        "first: &first {rp_id: localhost, origin: http://localhost:8765}\n"
        "second: &second {rp_id: ignored.invalid, origin: https://ignored.invalid}\n"
        "coordination: {maintainer: {<<: [*first, *second]}}\n",
        ("localhost", "http://localhost:8765", None),
        id="earlier-mapping-wins",
    ),
    pytest.param(
        "defaults: &base {rp_id: ignored.invalid, origin: https://ignored.invalid}\n"
        "coordination: {maintainer: {rp_id: localhost, <<: *base, origin: http://localhost:8765}}\n",
        ("localhost", "http://localhost:8765", None),
        id="explicit-keys-win",
    ),
    pytest.param(
        "coordination: {maintainer: {'<<': {rp_id: ignored.invalid}, "
        "rp_id: localhost, origin: http://localhost:8765}}\n",
        ("localhost", "http://localhost:8765", None),
        id="quoted-merge-key-is-literal",
    ),
])
def test_native_host_state_resolves_yaml_merge_precedence(tmp_path, text, expected):
    path = tmp_path / "config.yaml"
    path.write_text(text, encoding="utf-8")
    result = subprocess.run([_native(), "maintainer", "setup", "--host-state"],
                            env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    state = json.loads(result.stdout)
    assert (state["rp_id"], state["origin"], state["problem"]) == expected
    assert path.read_text(encoding="utf-8") == text


def test_native_host_state_still_refuses_duplicate_resolved_keys(tmp_path):
    path = tmp_path / "config.yaml"
    original = "other: {key: one, key: two}\n"
    path.write_text(original, encoding="utf-8")
    result = subprocess.run([_native(), "maintainer", "setup", "--host-state"],
                            env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert result.returncode != 0
    assert "cannot read the daemon configuration" in result.stderr
    assert path.read_text(encoding="utf-8") == original
    assert list(tmp_path.iterdir()) == [path]


@pytest.mark.parametrize("special", ["\u2028", "\u2029", "\ufffe", "\uffff", *map(chr, range(0x7f, 0xa0))])
def test_native_config_write_keeps_yaml_sensitive_unicode(tmp_path, special):
    import yaml
    path = tmp_path / "config.yaml"
    original = {"other": {"key" + special + "tail": "head" + special + "tail"}}
    path.write_text(yaml.safe_dump(original, allow_unicode=False), encoding="utf-8")
    result = subprocess.run([_native(), "maintainer", "setup", "--host-write",
                             "localhost", "http://localhost:8765"],
                            env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    after = yaml.safe_load(path.read_text(encoding="utf-8"))
    assert after["other"] == original["other"]


@pytest.mark.parametrize("text", ["2026-1-2", "2026-01-02suffix", "2026-01-02Tnot-a-time"])
def test_native_config_write_keeps_date_like_strings(tmp_path, text):
    import yaml
    path = tmp_path / "config.yaml"
    path.write_text("other: " + text + "\n", encoding="utf-8")
    result = subprocess.run([_native(), "maintainer", "setup", "--host-write",
                             "localhost", "http://localhost:8765"],
                            env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    assert yaml.safe_load(path.read_text(encoding="utf-8"))["other"] == text


# The problem the frozen Python _state() reported for each name value, the
# same merged or not (captured from it at 6ca817d70 on Windows and Linux).
NOT_STRINGS = "coordination.maintainer.rp_id and .origin must be strings"
NAME_SCALAR_PROBLEMS = {
    "2026-01-02": NOT_STRINGS,
    "!!timestamp 2026-01-02": NOT_STRINGS,
    "2026-01-02T01:02:03Z": NOT_STRINGS,
    "!!binary MjAyNi0wMS0wMg==": NOT_STRINGS,
    "'2026-01-02'": None,
    "!!str 2026-01-02": None,
    '"\\0maintainer-scalar:tag:yaml.org,2002:timestamp:2026-01-02"': "rp_id must be a lower-case hostname",
}


@pytest.mark.parametrize("value", list(NAME_SCALAR_PROBLEMS))
@pytest.mark.parametrize("merged", [False, True])
def test_native_host_state_preserves_name_scalar_validation(tmp_path, value, merged):
    expected = NAME_SCALAR_PROBLEMS[value]
    section = f"rp_id: {value}, origin: https://2026-01-02"
    original = (f"defaults: &base {{{section}}}\ncoordination: {{maintainer: {{<<: *base}}}}\n"
                if merged else f"coordination: {{maintainer: {{{section}}}}}\n")
    path = tmp_path / "config.yaml"
    path.write_text(original, encoding="utf-8")
    result = subprocess.run([_native(), "maintainer", "setup", "--host-state"],
                            env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["problem"] == expected
    if expected:
        checked = subprocess.run([_native(), "maintainer", "setup", "--check"],
                                 env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
        assert checked.returncode == 1, checked.stderr
        assert "not set up" in checked.stdout
    assert path.read_text(encoding="utf-8") == original
    assert list(tmp_path.iterdir()) == [path]


# The problem the frozen Python _state() reported for each cap (captured
# from it at 6ca817d70 on Windows and Linux).
NOT_A_WHOLE_NUMBER = ("coordination.maintainer.maintainer_per_recipient_per_hour must "
                      "be a whole number, 0 or more")
LARGE_CAP_PROBLEMS = {
    "9223372036854775808": None, "18446744073709551616": None, "1" + "0" * 60: None,
    "0x1" + "0" * 50: None, "0b1" + "0" * 200: None, "01" + "0" * 70: None,
    "1" + ":00" * 30: None, "-1" + "0" * 60: NOT_A_WHOLE_NUMBER,
    "'18446744073709551616'": NOT_A_WHOLE_NUMBER,
}


@pytest.mark.parametrize("cap", list(LARGE_CAP_PROBLEMS))
def test_native_host_state_preserves_large_integer_validation(tmp_path, cap):
    original = ("coordination:\n  maintainer:\n    rp_id: localhost\n"
                "    origin: http://localhost:8765\n"
                f"    maintainer_per_recipient_per_hour: {cap}\n")
    path = tmp_path / "config.yaml"
    path.write_text(original, encoding="utf-8")
    result = subprocess.run([_native(), "maintainer", "setup", "--host-state"],
                            env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["problem"] == LARGE_CAP_PROBLEMS[cap]
    assert path.read_text(encoding="utf-8") == original
    assert list(tmp_path.iterdir()) == [path]


@pytest.mark.parametrize("cap", [-1, True, 1.5, "7", None])
def test_native_setup_rejects_invalid_retained_rate_limit_before_backup(tmp_path, cap):
    import yaml
    path = tmp_path / "config.yaml"
    original = yaml.safe_dump({"coordination": {"maintainer": {
        "rp_id": "localhost", "origin": "http://localhost:8765",
        "maintainer_per_recipient_per_hour": cap}}})
    path.write_text(original, encoding="utf-8")
    command = [_native(), "maintainer", "setup"]
    state = subprocess.run(command + ["--host-state"], env=_native_env(tmp_path),
                           capture_output=True, text=True, timeout=20)
    assert state.returncode == 0, state.stderr
    expected = ("coordination.maintainer.maintainer_per_recipient_per_hour must "
                "be a whole number, 0 or more")
    assert json.loads(state.stdout)["problem"] == expected
    written = subprocess.run(command + ["--host-write", "localhost", "http://localhost:8765"],
                             env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    assert written.returncode == 2, written.stderr
    assert expected in written.stderr
    assert path.read_text(encoding="utf-8") == original
    assert list(tmp_path.iterdir()) == [path]


def test_native_setup_refuses_lite_before_config_mutation(tmp_path):
    from .fixture_daemon import FixtureDaemon, json_body
    data = tmp_path / "data" / "embedded_pg"
    data.mkdir(parents=True)
    (data / "PG_VERSION").write_text("17\n", encoding="utf-8")
    path = tmp_path / "config.yaml"
    path.write_text("memory: {preset: flat}\n", encoding="utf-8")
    daemon = FixtureDaemon({"/health": json_body({"auth": True})})
    try:
        result = subprocess.run([_native(), "maintainer", "setup", "--local", "--yes",
                                 "--port", daemon.url.rsplit(":", 1)[1]],
                                env=_native_env(tmp_path), capture_output=True, text=True, timeout=20)
    finally:
        daemon.close()
    assert result.returncode == 4, result.stderr
    # The plain lite-tier refusal (rust/shim/src/cli/retired.rs), naming no
    # Python command and no Phase 4 label.
    assert "holds a lite-tier bank (embedded PostgreSQL)" in result.stderr, result.stderr
    assert "phase4" not in result.stderr and "python -m" not in result.stderr
    assert path.read_text(encoding="utf-8") == "memory: {preset: flat}\n"
    assert not list(tmp_path.glob("config.yaml.*"))


def test_native_maintainer_forwarding_preserves_container_exit_status(tmp_path):
    import os
    import shlex
    import sys

    expected = 257 if os.name == "nt" else 7
    script = tmp_path / "docker_fixture.py"
    script.write_text(
        "import sys\na = sys.argv[1:]\n"
        "if a[0] == 'inspect':\n"
        " print('true' if a[2] == '{{.State.Running}}' else 'rust')\n"
        "else:\n"
        " assert a[0] == 'exec' and a[-2:] == ['maintainer', 'list'], a\n"
        f" raise SystemExit({expected})\n", encoding="utf-8")
    docker = tmp_path / ("docker.cmd" if os.name == "nt" else "docker")
    wrapper = (f'@echo off\r\n"{sys.executable}" "{script}" %*\r\nexit /b %errorlevel%\r\n'
               if os.name == "nt" else
               f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(script))} "$@"\n')
    docker.write_text(wrapper, encoding="utf-8")
    docker.chmod(0o700)
    env = _native_env(tmp_path)
    env["PSEUDOLIFE_DOCKER"] = str(docker)
    result = subprocess.run([_native(), "maintainer", "list"], env=env,
                            capture_output=True, text=True, timeout=20)
    assert result.returncode == expected, result.stderr


PENDING, WORKING = "-dashKeyAAAA_the_pending_key", "phoneKeyBBBB_the_working_key"


@pytest.fixture
def key_bank():
    from .rows import _bank
    name = _bank.name("pl_cf_setup_native")
    url = _bank.create(name)
    try:
        with _bank.connect(name, autocommit=True) as conn:
            for credential, state in ((PENDING, "pending"), (WORKING, "active")):
                conn.execute(
                    "INSERT INTO maintainer_passkeys (credential_id,public_key,alg,label,enrolled_by,state,"
                    "active_from,created_at) VALUES (%s,'',-8,'Chrome on Windows','bootstrap',%s,1,1)",
                    (credential, state))
        yield name, url
    finally:
        _bank.drop(name)


def _reject(tmp_path, url, credential):
    env = dict(_native_env(tmp_path), PSEUDOLIFE_MCP_DATABASE_URL=url)
    return subprocess.Popen([_native(), "maintainer", "setup", "--host-reject", credential[:12]],
                            env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)


def _answer(process):
    out, err = process.communicate(timeout=30)
    assert process.returncode == 0, err
    return json.loads(out)


def _states(conn):
    return dict(conn.execute("SELECT credential_id, state FROM maintainer_passkeys").fetchall())


def test_no_ends_a_key_only_while_it_waits(tmp_path, key_bank):
    from .rows import _bank
    name, url = key_bank
    with _bank.connect(name, autocommit=True) as conn:
        assert _answer(_reject(tmp_path, url, WORKING)) == {"removed": False}
        assert _states(conn) == {PENDING: "pending", WORKING: "active"}
        assert _answer(_reject(tmp_path, url, PENDING)) == {"removed": True}
        assert _states(conn) == {PENDING: "revoked", WORKING: "active"}
        assert _answer(_reject(tmp_path, url, PENDING)) == {"removed": False}
        changes = conn.execute("SELECT payload FROM coordination_events WHERE event='maintainer_key'").fetchall()
        assert [json.loads(row[0])["change"] for row in changes] == ["revoke"]


def test_a_yes_in_another_window_that_holds_the_key_wins_over_a_no(tmp_path, key_bank):
    """The other window's yes is written but not yet committed when the no
    arrives: the no waits for it, and then leaves the working key alone."""
    from .rows import _bank
    name, url = key_bank
    with _bank.connect(name, autocommit=True) as watch, _bank.connect(name) as other:
        other.execute("UPDATE maintainer_passkeys SET state='active' WHERE credential_id=%s", (PENDING,))
        process = _reject(tmp_path, url, PENDING)
        deadline = time.monotonic() + 20
        while not watch.execute("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() "
                                "AND wait_event_type='Lock'").fetchone()[0]:
            assert process.poll() is None and time.monotonic() < deadline, "the no never waited for the key"
            time.sleep(0.02)
        other.commit()
        assert _answer(process) == {"removed": False}
        assert _states(watch)[PENDING] == "active"
