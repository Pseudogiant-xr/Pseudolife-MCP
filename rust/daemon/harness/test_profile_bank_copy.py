"""The profile's bank copy: dump check, credential rewrite, offline config.

The database cases run the rewrite through ``docker exec psql`` on a
throwaway PostgreSQL with no volume (``tmpfs``) on an internal network; they
skip only where no Docker engine answers.
"""
from __future__ import annotations

import gzip
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import uuid
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(REPO))

import database_gate  # noqa: E402
import profile_bank_copy as copies  # noqa: E402

SECRET = "s" * 40
LIVE = "a" * 64  # a live-shaped SHA-256 hex value
DATABASE = "pl_cf_prof_copy"


def _psql(cid: str, script: str) -> str:
    done = subprocess.run(["docker", "exec", "-i", cid, "psql", "-X", "-q", "-At", "-v", "ON_ERROR_STOP=1",
                           "-U", "pseudolife", "-d", DATABASE, "-f", "-"],
                          input=script, capture_output=True, text=True, encoding="utf-8")
    if done.returncode:
        raise RuntimeError(done.stderr[-400:])
    return done.stdout


@pytest.mark.parametrize("text, whole", [
    ("SELECT 1;\n--\n-- PostgreSQL database dump complete\n--\n", True),
    ("SELECT 1;\n", False),
    ("-- PostgreSQL database dump complete\n" + "x" * 5000, False),
])
def test_a_dump_is_complete_only_with_its_end_marker(tmp_path, text, whole):
    path = tmp_path / "dump.sql.gz"
    with gzip.open(path, "wt", encoding="utf-8") as out:
        out.write(text)
    assert copies.dump_complete(path) is whole


def test_offline_config_turns_every_outbound_path_off_and_keeps_the_rest():
    live = {"memory": {"miras": {"preset": "flat"}, "dream": {"extractor_base_url": "http://h:1/v1",
            "fallback_base_url": "http://h:2/v1", "extractor_model": "m",
            "extractor_api_key": "k1", "fallback_api_key": "k2"},
            "deep_dream": {"judge_url": "http://h:3", "judge_third_url": "http://h:4"}}}
    cfg = copies.offline_config(live)
    dream, deep = cfg["memory"]["dream"], cfg["memory"]["deep_dream"]
    assert dream["extractor_base_url"] == dream["fallback_base_url"] == "" and not dream["enabled"]
    assert deep["judge_url"] == deep["judge_third_url"] == "" and not deep["judges_enabled"]
    assert not deep["auto_tick"] and not dream["stall_notice"] and not cfg["updates"]["check_releases"]
    assert cfg["memory"]["miras"] == {"preset": "flat"} and dream["extractor_model"] == "m"
    assert not any(k.endswith("api_key") for k in dream)
    assert live["memory"]["dream"]["extractor_base_url"] == "http://h:1/v1"  # not mutated


# A pull refused by the registry or the network on the way, which a few
# seconds may clear; any other refusal, a missing tag above all, fails at once
# (#2341). A copy of rust/daemon/test_container.py's rule, whose tests hold one
# sample for each form; the test below keeps the two copies equal.
PULL_TRANSIENT = re.compile(
    r"\b5\d\d (?:Internal Server Error|Bad Gateway|Service Unavailable|Gateway Time-?out)\b"
    r"|i/o timeout|TLS handshake timeout|connection timed out|connection reset by peer|connection refused"
    r"|Client\.Timeout exceeded|context deadline exceeded|unexpected EOF|\": EOF\s*$|server sent GOAWAY"
    r"|temporary failure in name resolution|server misbehaving", re.IGNORECASE | re.MULTILINE)
PULL_BACKOFF = (5, 10, 20)  # seconds before each retry: four attempts within 35 s


def test_the_pull_rule_is_test_containers_own():
    """The pattern, its flags and the waits equal test_container.py's, read
    from its source (importing it would ask the Docker engine at import)."""
    import ast
    tree = ast.parse((REPO / "rust/daemon/test_container.py").read_text(encoding="utf-8"))
    theirs = {node.targets[0].id: node.value for node in tree.body
              if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name)}
    rule = theirs["PULL_TRANSIENT"]
    assert ast.literal_eval(rule.args[0]) == PULL_TRANSIENT.pattern
    assert ast.unparse(rule.args[1]) == "re.IGNORECASE | re.MULTILINE"
    assert PULL_TRANSIENT.flags & (re.IGNORECASE | re.MULTILINE) == re.IGNORECASE | re.MULTILINE
    assert ast.literal_eval(theirs["PULL_BACKOFF"]) == PULL_BACKOFF


def _pull(image: str, docker=("docker",), sleep=time.sleep) -> subprocess.CompletedProcess:
    """`docker pull -q image`, retried only while the registry or network
    refuses it; returns the last attempt's result."""
    for wait in (*PULL_BACKOFF, None):
        result = subprocess.run([*docker, "pull", "-q", image], capture_output=True, text=True,
                                encoding="utf-8", errors="replace", timeout=600)
        if result.returncode == 0 or wait is None or not PULL_TRANSIENT.search(result.stderr):
            return result
        sleep(wait)


# A stand-in for `docker`: records each call and answers with the next of its
# planned (exit code, stderr) outcomes, repeating the last.
FAKE_DOCKER = """
import json, sys
from pathlib import Path
state = Path(sys.argv[1])
plan = json.loads(state.read_text(encoding="utf-8"))
plan["calls"].append(sys.argv[2:])
code, stderr = plan["outcomes"][min(len(plan["calls"]), len(plan["outcomes"])) - 1]
state.write_text(json.dumps(plan), encoding="utf-8")
sys.stderr.write(stderr)
sys.exit(code)
"""
# The refusal the disposable-image job failed on (#2341).
OUTAGE = ('Error response from daemon: unknown: failed to resolve reference "docker.io/library/python:3.12-slim-bookworm": '
          'failed to authorize: failed to fetch oauth token: unexpected status from POST request to '
          'https://auth.docker.io/token: 504 Gateway Timeout\n')
MISSING_TAG = ("Error response from daemon: manifest for example/no-such-image:latest not found: "
               "manifest unknown: manifest unknown\n")


@pytest.mark.parametrize("outcomes,code,calls,slept", [
    ([(1, OUTAGE), (0, "")], 0, 2, [5]),        # a registry outage is retried until the pull succeeds
    ([(1, OUTAGE)], 1, 4, [5, 10, 20]),         # one that outlasts the retries fails with its cause
    ([(1, MISSING_TAG), (0, "")], 1, 1, []),    # a missing tag fails at once
    ([(1, "Error response from daemon: toomanyrequests: You have reached your pull rate limit.\n"), (0, "")],
     1, 1, []),                                 # a refusal waiting does not clear fails at once
], ids=["outage-then-success", "outage-outlasts", "missing-tag", "rate-limit"])
def test_the_throwaway_image_pull_retries_only_a_registry_or_network_refusal(tmp_path, outcomes, code, calls, slept):
    script, state = tmp_path / "docker.py", tmp_path / "state.json"
    script.write_text(FAKE_DOCKER, encoding="utf-8")
    state.write_text(json.dumps({"outcomes": outcomes, "calls": []}), encoding="utf-8")
    waits = []
    result = _pull("pgvector/pgvector:0.8.7-pg18-bookworm", docker=(sys.executable, str(script), str(state)),
                   sleep=waits.append)
    assert result.returncode == code, result.stderr
    assert json.loads(state.read_text(encoding="utf-8"))["calls"] == [
        ["pull", "-q", "pgvector/pgvector:0.8.7-pg18-bookworm"]] * calls
    assert waits == slept
    if code:
        assert outcomes[0][1] in result.stderr


def _engine() -> bool:
    """A Linux engine (a Windows runner's engine runs Windows containers)."""
    try:
        done = subprocess.run(["docker", "info", "--format", "{{.OSType}}"], capture_output=True,
                              text=True, timeout=20)
    except (OSError, subprocess.TimeoutExpired):
        return False
    return done.returncode == 0 and done.stdout.strip() == "linux"


@pytest.fixture(scope="module")
def throwaway_pg():
    if not _engine():
        database_gate.unavailable("no Linux Docker engine answers here",
                                  "start Docker with Linux containers (on Windows, Docker Desktop "
                                  "switched to Linux containers) and rerun; this case needs a "
                                  "throwaway PostgreSQL it can administer")
    image = os.environ.get("PSEUDOLIFE_PROFILE_TEST_PG_IMAGE", "pgvector/pgvector:0.8.7-pg18-bookworm")
    # `docker run` would pull a missing image itself, without a retry (#2341);
    # an image already here, a locally built one included, is used as it is.
    if subprocess.run(["docker", "image", "inspect", image], capture_output=True, timeout=60).returncode:
        pulled = _pull(image)
        assert pulled.returncode == 0, f"docker pull {image} failed: {pulled.stderr}"
    name = f"plproftest-{uuid.uuid4().hex[:10]}"
    subprocess.run(["docker", "network", "create", "--internal", name], check=True, capture_output=True)
    cid = subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "--network", name,
                          "--tmpfs", "/var/lib/postgresql", "--memory", "512m",
                          "-e", "POSTGRES_USER=pseudolife", "-e", "POSTGRES_PASSWORD=throwaway",
                          "-e", f"POSTGRES_DB={DATABASE}", image],
                         check=True, capture_output=True, text=True).stdout.strip()
    try:
        # Over TCP: the image's first-start server listens on its socket only.
        for _ in range(60):
            if subprocess.run(["docker", "exec", cid, "pg_isready", "-h", "127.0.0.1", "-U",
                               "pseudolife", "-d", DATABASE], capture_output=True).returncode == 0:
                break
            time.sleep(1)
        else:
            raise RuntimeError("the throwaway PostgreSQL did not become ready in 60 s")
        # The daemon's own base DDL (its first line is a version comment).
        schema = (REPO / "rust/daemon/src/storage/schema.sql").read_text(encoding="utf-8")
        _psql(cid, "CREATE EXTENSION IF NOT EXISTS vector;\n" + schema)
        yield cid
    finally:
        subprocess.run(["docker", "stop", cid], capture_output=True)
        subprocess.run(["docker", "network", "rm", name], capture_output=True)


def _rows(cid: str, sql: str) -> list[list[str]]:
    out = _psql(cid, sql + ";\n")
    return [line.split("|") for line in out.splitlines() if line]


def _plant_live_credentials(cid: str) -> None:
    _psql(cid, f"""
TRUNCATE principals, coordination_agents, console_sessions, console_signin_codes,
  maintainer_passkeys, maintainer_bootstrap, maintainer_nonces, rejected_bearers CASCADE;
DELETE FROM meta WHERE key IN ('maintainer_secret_v1', 'dream_ack_secret_v1');
INSERT INTO principals (principal, token_hash, code_hash, code_expires_at, paired_code_hash, created_at)
  VALUES ('paired-laptop', '{LIVE}', '{"b" * 64}', 9e9, '{"c" * 64}', 1), ('pending', NULL, '{"d" * 64}', 9e9, NULL, 1);
INSERT INTO coordination_agents (agent_id, principal, credential_hash, created_at, last_activity)
  VALUES ('{"1" * 32}', 'claude-code', '{"e" * 64}', 1, 1), ('{"2" * 32}', 'codex', NULL, 1, 1);
INSERT INTO meta (key, value) VALUES ('maintainer_secret_v1', '"{"f" * 64}"'), ('dream_ack_secret_v1', '"{"0" * 64}"');
INSERT INTO console_sessions (session_id, token_hash, principal, source, issuer, method, created_at, expires_at)
  VALUES ('s1', '{"9" * 64}', 'maintainer', 'console', 'daemon', 'passkey', 1, 9e9);
INSERT INTO console_signin_codes (code_hash, principal, source, issuer, origin, expires_at, created_at)
  VALUES ('{"8" * 64}', 'maintainer', 'console', 'daemon', 'https://x', 9e9, 1);
INSERT INTO maintainer_passkeys (credential_id, public_key, alg, label, enrolled_by, state, created_at)
  VALUES ('cred', '\\x00', -7, 'key', 'maintainer', 'active', 1);
INSERT INTO maintainer_bootstrap (code_hash, expires_at) VALUES ('{"7" * 64}', 9e9);
INSERT INTO maintainer_nonces (nonce, expires_at) VALUES ('n1', 9e9);
INSERT INTO principals (principal, token_hash, created_at, revoked_at) VALUES ('revoked-box', '{"6" * 64}', 1, 2);
TRUNCATE client_sessions;
INSERT INTO client_sessions (session_key, registered_via, principal, started_at)
  VALUES ('k1', 'hook', 'revoked-box', 1), ('k2', 'hook', 'codex', 1), ('k3', 'hook', NULL, 1);
""")


def test_credential_rewrite_leaves_no_live_value(throwaway_pg):
    cid = throwaway_pg
    _plant_live_credentials(cid)
    _psql(cid, copies.credential_sql(SECRET))

    def hashed(kind, name):
        token = hashlib.sha256(f"{SECRET}:{kind}:{name}".encode()).hexdigest()
        return hashlib.sha256(token.encode()).hexdigest()

    assert _rows(cid, "SELECT principal, token_hash, code_hash, code_expires_at, paired_code_hash "
                 "FROM principals ORDER BY 1") == [
        ["paired-laptop", hashed("principal", "paired-laptop"), "", "", ""], ["pending", "", "", "", ""],
        ["revoked-box", hashed("principal", "revoked-box"), "", "", ""]]
    assert _rows(cid, "SELECT agent_id, credential_hash FROM coordination_agents ORDER BY 1") == [
        ["1" * 32, hashed("agent", "1" * 32)], ["2" * 32, ""]]
    meta = dict(_rows(cid, "SELECT key, value #>> '{}' FROM meta WHERE key LIKE '%secret_v1'"))
    assert set(meta) == set(copies.META_SECRETS)
    assert all(re.fullmatch(r"[0-9a-f]{64}", v) and v not in ("f" * 64, "0" * 64) for v in meta.values())
    for table in copies.CLEARED_TABLES:
        assert _rows(cid, f"SELECT count(*) FROM {table}") == [["0"]], table


def test_the_rewrite_check_fails_closed_when_a_live_value_survives(throwaway_pg):
    cid = throwaway_pg
    _plant_live_credentials(cid)
    sql = copies.credential_sql(SECRET)
    skipped = re.sub(r"UPDATE coordination_agents SET credential_hash.*?;\n", "", sql, flags=re.S)
    assert skipped != sql
    with pytest.raises(RuntimeError, match="left a live credential"):
        _psql(cid, skipped)
    # The whole transaction rolled back: the live value is still there, unrewritten.
    assert _rows(cid, "SELECT credential_hash FROM coordination_agents WHERE credential_hash IS NOT NULL") \
        == [["e" * 64]]
