"""The mirror seed's refusals, credential rewrite and overlay shape.

The database case runs the rewrite through ``docker exec psql`` exactly as
``seed.py`` does, on a throwaway PostgreSQL with no volume (``tmpfs``) on an
internal network; it skips only where no Docker engine answers.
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
import yaml

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(REPO))

import database_gate  # noqa: E402
import seed  # noqa: E402

SECRET = "s" * 40
LIVE = "a" * 64  # a live-shaped SHA-256 hex value


@pytest.mark.parametrize("dsn", [
    "postgresql://pseudolife@pseudolife-pg:5432/pl_cf_mir_seed",
    "postgresql://pseudolife@PSEUDOLIFE-MCP-POSTGRES:5432/pl_cf_mir_seed",
    "postgresql://pseudolife@127.0.0.1:5433/pl_cf_mir_seed",
    "postgresql://pseudolife@localhost:5433/pl_cf_mir_seed",
    "postgresql://pseudolife@mirror-pg:5432/pseudolife_memory",
    "postgresql://pseudolife@mirror-pg:5432/pl_cf_w2e_x",
    "postgresql://pseudolife@mirror-pg:notaport/pl_cf_mir_seed",
    "mysql://mirror-pg/pl_cf_mir_seed",
])
def test_live_or_foreign_dsn_is_refused(dsn):
    with pytest.raises(seed.Refused, match="Nothing was changed|nothing was changed"):
        seed.refuse_live_dsn(dsn)


@pytest.mark.parametrize("dsn", [seed.DEFAULT_DSN,
                                 "postgresql://u@127.0.0.1:5432/pl_cf_mir_bank",
                                 "postgres://u:p@mirror-pg/pl_cf_mir_home"])
def test_mirror_dsn_near_misses_are_admitted(dsn):
    assert seed.MIRROR_DB.fullmatch(seed.refuse_live_dsn(dsn)[2])


def test_a_cluster_holding_the_production_bank_is_refused():
    with pytest.raises(seed.Refused, match="live bank's PostgreSQL"):
        seed.refuse_live_server({"database": "pl_cf_mir_seed", "has_production": True})
    with pytest.raises(seed.Refused, match="outside"):
        seed.refuse_live_server({"database": "postgres", "has_production": False})
    seed.refuse_live_server({"database": "pl_cf_mir_seed", "has_production": False})


class FakeDocker(seed.Docker):
    """Records every docker call; answers psql with canned server facts."""

    def __init__(self, tmp: Path, *, production=False, project=seed.MIRROR_PROJECT,
                 daemon=False, free=100 * 1024 ** 3, ports=None, name=None,
                 production_after_restore=False, rewrite_fails=False, seed_comment=None,
                 quiet_comment=None):
        self.calls, self.production, self.project = [], production, project
        self.daemon, self.free, self.ports, self.tmp = daemon, free, ports or {}, tmp
        self.name, self.production_after_restore = name, production_after_restore
        self.rewrite_fails = rewrite_fails
        self.comments = {seed.SEED_DB: seed_comment, seed.QUIET_DB: quiet_comment}

    def run(self, args, input=None, redact=""):
        self.calls.append((args, input))
        if args[0] == "ps":
            service = args[-1].rsplit("=", 1)[1]
            return "" if service == "mirror-daemon" and not self.daemon else f"id-{service}\n"
        if args[0] == "inspect":
            return json.dumps([{"Name": "/" + (self.name or args[1]), "Config": {"Labels": {
                "com.docker.compose.project": self.project}}, "NetworkSettings": {"Ports": self.ports}}])
        if args[0] == "info":
            return str(self.tmp)
        if args[0] == "exec" and "df" in args:  # the engine's own storage, as the restore fills it
            if self.free is None:
                raise SystemExit("docker exec failed (exit 1): df: not found")
            return ("Filesystem 1024-blocks Used Available Capacity Mounted on\n"
                    f"/dev/x 99999999 1 {self.free // 1024} 1% /var/lib/postgresql\n")
        if args[0] == "exec" and input and b"shobj_description" in input:
            database = input.decode().split("datname = '")[1].split("'")[0]
            return (self.comments.get(database) or "") + "\n"
        if args[0] == "exec" and input and b"current_database(), EXISTS" in input:
            database = args[args.index("-d") + 1]
            live = self.production or (self.production_after_restore and database == seed.RESTORE_DB)
            return f"{database}|{'t' if live else 'f'}\n"
        if args[0] == "exec" and input and b"mirror_live_values" in input and self.rewrite_fails:
            raise SystemExit("docker exec failed (exit 3): mirror credential rewrite left a live credential")
        if args[0] == "exec" and input and b"pg_database_size" in input:
            return "284000000|59\n"
        return ""

    def changed(self) -> bool:
        return any(a[0] == "exec" and (a[2] == "bash" or (i and b"current_database(), EXISTS" not in i))
                   for a, i in self.calls)

    def statements(self) -> list[str]:
        return [(i or b"").decode() for a, i in self.calls if a[0] == "exec" and i]


def backups(tmp: Path, complete=True) -> Path:
    d = tmp / "backups"
    d.mkdir()
    body = b"COPY entries FROM stdin;\n\\.\n" + (seed.DUMP_COMPLETE + b"\n" if complete else b"")
    with gzip.open(d / "pseudolife_memory-20261106-031701.sql.gz", "wb") as f:
        f.write(body)
    (d / "pseudolife_memory-20261107-031701.sql.gz.part").write_bytes(b"")
    return d


@pytest.mark.parametrize("case,match", [
    ({"production": True}, "live bank's PostgreSQL"),
    ({"project": seed.LIVE_PROJECT}, "not the mirror's"),
    ({"name": "pseudolife-mcp-postgres"}, "not the mirror's"),
    ({"ports": {"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": "5433"}]}}, "live port"),
    ({"daemon": True}, "daemon is running"),
    ({"free": 7 * 1024 ** 3}, "below the 8 GiB floor"),
])
def test_seed_refuses_before_changing_anything(tmp_path, monkeypatch, case, match):
    monkeypatch.setattr(seed.shutil, "disk_usage",
                        lambda p: type("U", (), {"free": case.get("free", 100 * 1024 ** 3)}))
    docker = FakeDocker(tmp_path, **case)  # free: what df says inside the engine
    with pytest.raises(seed.Refused, match=match):
        seed.seed(docker, backups(tmp_path), SECRET)
    assert not docker.changed(), docker.calls


def test_seed_refuses_an_incomplete_dump_and_a_live_dsn(tmp_path, monkeypatch):
    monkeypatch.setattr(seed.shutil, "disk_usage", lambda p: type("U", (), {"free": 10 ** 12}))
    docker = FakeDocker(tmp_path)
    with pytest.raises(seed.Refused, match="incomplete"):
        seed.seed(docker, backups(tmp_path, complete=False), SECRET)
    with pytest.raises(seed.Refused, match="live PostgreSQL"):
        seed.seed(docker, tmp_path, SECRET, dsn="postgresql://p@127.0.0.1:5433/pl_cf_mir_seed")
    with pytest.raises(seed.Refused, match="at least 32"):
        seed.seed(docker, tmp_path, "short")
    assert not docker.changed()


@pytest.mark.parametrize("case,match", [({"production_after_restore": True}, "live bank's PostgreSQL"),
                                        ({"rewrite_fails": True}, "left a live credential")])
def test_a_failure_after_the_restore_drops_it_and_leaves_no_seed(tmp_path, monkeypatch, case, match):
    monkeypatch.setattr(seed.shutil, "disk_usage", lambda p: type("U", (), {"free": 10 ** 12}))
    docker = FakeDocker(tmp_path, **case)
    with pytest.raises(SystemExit, match=match):
        seed.seed(docker, backups(tmp_path), SECRET)
    done = docker.statements()
    assert done[-1] == f"DROP DATABASE IF EXISTS {seed.RESTORE_DB} WITH (FORCE);\n"
    assert not any("RENAME" in s or "TEMPLATE" in s for s in done)


def test_seed_restores_rewrites_then_clones(tmp_path, monkeypatch):
    monkeypatch.setattr(seed.shutil, "disk_usage", lambda p: type("U", (), {"free": 10 ** 12}))
    docker = FakeDocker(tmp_path)
    record = seed.seed(docker, backups(tmp_path), SECRET)
    assert record["backup"] == "pseudolife_memory-20261106-031701.sql.gz"
    assert record["schema_version"] == "59" and record["database_bytes"] == 284000000
    execs = [(a, i) for a, i in docker.calls if a[0] == "exec"]
    restore = next(a for a, _ in execs if a[2] == "bash")
    # Positional arguments only: the backup name never reaches the script text.
    assert restore[-3:] == ["bash", record["backup"], seed.RESTORE_DB] and "$1" in restore[6]
    assert restore[3:5] == ["-o", "pipefail"]
    order = [("restore" if a[2] == "bash" else (i or b"").decode()) for a, i in execs]
    rewrite = next(n for n, s in enumerate(order) if "mirror_live_values" in s)
    renamed = next(n for n, s in enumerate(order) if "RENAME TO" in s)
    assert order.index("restore") < rewrite < renamed
    assert f"RENAME TO {seed.SEED_DB}" in order[renamed] and f"TEMPLATE {seed.SEED_DB}" in order[renamed]
    assert all(SECRET not in " ".join(a) for a, _ in docker.calls)  # stdin only, never argv


def test_errors_never_echo_the_secret(monkeypatch):
    done = subprocess.CompletedProcess([], 1, b"", f"LINE 3: ...'{SECRET}:principal:'".encode())
    monkeypatch.setattr(seed.subprocess, "run", lambda *a, **k: done)
    with pytest.raises(SystemExit) as e:
        seed.Docker().psql("cid", "pl_cf_mir_seed", "SELECT 1", redact=SECRET)
    assert SECRET not in str(e.value) and "<secret>" in str(e.value)


def test_health_refuses_a_mirror_serving_without_a_bearer(tmp_path, monkeypatch):
    docker = FakeDocker(tmp_path, daemon=True)
    real = docker.run
    monkeypatch.setattr(docker, "run", lambda args, input=None, redact="": json.dumps(
        {"status": "ok", "ready": True, "auth": False, "schema": 59})
        if args[0] == "exec" and "curl" in args else real(args, input, redact))
    with pytest.raises(seed.Refused, match="without a bearer"):
        seed.health(docker, 5)


def test_tokens_env_maps_replay_tokens_to_live_names_only():
    env = seed.tokens_env(SECRET, ["claude-code", "default", "daemon", "codex", "a,b"])
    pairs = re.search(r"PSEUDOLIFE_MIRROR_TOKENS=(.*)", env).group(1).split(",")
    assert [p.rsplit(":", 1)[1] for p in pairs] == ["claude-code", "codex"]
    assert pairs[0].rsplit(":", 1)[0] == seed.replay_token(SECRET, "principal", "claude-code")
    assert seed.replay_token(SECRET, "principal", "x") != seed.replay_token(SECRET + "x", "principal", "x")


def test_mirror_config_turns_every_outbound_path_off_and_keeps_the_rest():
    live = {"memory": {"miras": {"preset": "flat"}, "dream": {"extractor_base_url": "http://h:1/v1",
            "fallback_base_url": "http://h:2/v1", "extractor_model": "m",
            "extractor_api_key": "k1", "fallback_api_key": "k2"},
            "deep_dream": {"judge_url": "http://h:3", "judge_third_url": "http://h:4"}}}
    cfg = seed.mirror_config(live)
    dream, deep = cfg["memory"]["dream"], cfg["memory"]["deep_dream"]
    assert dream["extractor_base_url"] == dream["fallback_base_url"] == "" and not dream["enabled"]
    assert deep["judge_url"] == deep["judge_third_url"] == "" and not deep["judges_enabled"]
    assert not deep["auto_tick"] and not dream["stall_notice"] and not cfg["updates"]["check_releases"]
    assert cfg["memory"]["miras"] == {"preset": "flat"} and dream["extractor_model"] == "m"
    assert not any(k.endswith("api_key") for k in dream)
    assert live["memory"]["dream"]["extractor_base_url"] == "http://h:1/v1"  # not mutated


def test_overlay_has_no_route_out_and_no_live_credentials():
    text = (REPO / "ops" / "docker-compose.rust-mirror.yml").read_text(encoding="utf-8")
    doc = yaml.safe_load(text)
    assert doc["name"] == seed.MIRROR_PROJECT
    assert doc["networks"] == {"mirror": {"internal": True}}
    for name, svc in doc["services"].items():
        assert "ports" not in svc and "network_mode" not in svc, name
        assert "build" not in svc and svc["pull_policy"] == "never", name  # never retags live images
        assert svc["networks"] == ["mirror"] and svc["oom_score_adj"] == 1000, name
        assert svc["mem_limit"] and svc["memswap_limit"] == svc["mem_limit"], name
    pg, daemon = doc["services"]["mirror-pg"], doc["services"]["mirror-daemon"]
    assert any(v.endswith(":/backups:ro") for v in pg["volumes"])
    assert daemon["user"] == "10001:10001" and daemon["cap_drop"] == ["ALL"]
    env = daemon["environment"]
    for key in ("TZ", "PSEUDOLIFE_WRITER_ID", "PSEUDOLIFE_MCP_TOOLSET"):
        assert key in env
    assert env["PSEUDOLIFE_MCP_TOKENS"] == "${PSEUDOLIFE_MIRROR_TOKENS:-}"  # mirror-pg starts first
    assert env["PSEUDOLIFE_MCP_TOKEN"] == "${PSEUDOLIFE_MIRROR_TOKEN:-}"
    # ...and the daemon fails closed without it, before the image's entry point runs.
    guard = daemon["entrypoint"]
    assert guard[:2] == ["sh", "-c"] and guard[2].startswith('[ -n "$$PSEUDOLIFE_MCP_TOKENS" ] || {')
    assert "exit 64" in guard[2] and guard[2].endswith('exec /usr/local/bin/provision-daemon-models "$$@"')
    assert daemon["command"] == ["pseudolife-daemon"]
    assert "${PSEUDOLIFE_MCP_TOKEN" not in text  # the live bearers are never interpolated
    assert env["PSEUDOLIFE_RELEASE_CHECK"] == "0" and float(env["PSEUDOLIFE_SESSION_IDLE_SECONDS"]) > 1e7
    dsn = re.sub(r"\$\{[^}]*\}", "pw", env["PSEUDOLIFE_MCP_DATABASE_URL"])
    assert seed.refuse_live_dsn(dsn)[2] == seed.BANK_DB
    assert any(v.endswith(":/models:ro") for v in daemon["volumes"])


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
    image = os.environ.get("PSEUDOLIFE_MIRROR_TEST_PG_IMAGE", "pgvector/pgvector:0.8.7-pg18-bookworm@sha256:38681dc6eaf55308e2a4c6de392d131652dcfac70e1263e35cd9b5ea3fe39782")
    # `docker run` would pull a missing image itself, without a retry (#2341);
    # an image already here, a locally built one included, is used as it is.
    if subprocess.run(["docker", "image", "inspect", image], capture_output=True, timeout=60).returncode:
        pulled = _pull(image)
        assert pulled.returncode == 0, f"docker pull {image} failed: {pulled.stderr}"
    name = f"plmirtest-{uuid.uuid4().hex[:10]}"
    subprocess.run(["docker", "network", "create", "--internal", name], check=True, capture_output=True)
    cid = subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "--network", name,
                          "--tmpfs", "/var/lib/postgresql", "--memory", "512m",
                          "-e", "POSTGRES_USER=pseudolife", "-e", "POSTGRES_PASSWORD=throwaway",
                          "-e", "POSTGRES_DB=pl_cf_mir_seed", image],
                         check=True, capture_output=True, text=True).stdout.strip()
    try:
        # Over TCP: the image's first-start server listens on its socket only.
        for _ in range(60):
            if subprocess.run(["docker", "exec", cid, "pg_isready", "-h", "127.0.0.1", "-U",
                               "pseudolife", "-d", "pl_cf_mir_seed"], capture_output=True).returncode == 0:
                break
            time.sleep(1)
        else:
            raise RuntimeError("the throwaway PostgreSQL did not become ready in 60 s")
        # The daemon's own base DDL (its first line is a version comment).
        schema = (REPO / "rust/daemon/src/storage/schema.sql").read_text(encoding="utf-8")
        seed.Docker().psql(cid, "pl_cf_mir_seed", "CREATE EXTENSION IF NOT EXISTS vector;\n" + schema)
        yield cid
    finally:
        subprocess.run(["docker", "stop", cid], capture_output=True)
        subprocess.run(["docker", "network", "rm", name], capture_output=True)


def _rows(cid: str, sql: str) -> list[list[str]]:
    out = seed.Docker().psql(cid, "pl_cf_mir_seed", sql + ";\n")
    return [line.split("|") for line in out.splitlines() if line]


def _plant_live_credentials(cid: str) -> None:
    seed.Docker().psql(cid, "pl_cf_mir_seed", f"""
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
    seed.Docker().psql(cid, "pl_cf_mir_seed", seed.credential_sql(SECRET))

    def hashed(kind, name):
        return hashlib.sha256(seed.replay_token(SECRET, kind, name).encode()).hexdigest()

    assert _rows(cid, "SELECT principal, token_hash, code_hash, code_expires_at, paired_code_hash "
                 "FROM principals ORDER BY 1") == [
        ["paired-laptop", hashed("principal", "paired-laptop"), "", "", ""], ["pending", "", "", "", ""],
        ["revoked-box", hashed("principal", "revoked-box"), "", "", ""]]
    # Environment bearers only for names with no stored row: a revoked
    # machine stays revoked in the mirror.
    assert _rows(cid, seed.TOKEN_PRINCIPALS_SQL) == [["claude-code"], ["codex"]]
    assert _rows(cid, "SELECT agent_id, credential_hash FROM coordination_agents ORDER BY 1") == [
        ["1" * 32, hashed("agent", "1" * 32)], ["2" * 32, ""]]
    meta = dict(_rows(cid, "SELECT key, value #>> '{}' FROM meta WHERE key LIKE '%secret_v1'"))
    assert set(meta) == set(seed.META_SECRETS)
    assert all(re.fullmatch(r"[0-9a-f]{64}", v) and v not in ("f" * 64, "0" * 64) for v in meta.values())
    for table in seed.CLEARED_TABLES:
        assert _rows(cid, f"SELECT count(*) FROM {table}") == [["0"]], table


def test_the_rewrite_check_fails_closed_when_a_live_value_survives(throwaway_pg):
    cid = throwaway_pg
    _plant_live_credentials(cid)
    sql = seed.credential_sql(SECRET)
    skipped = re.sub(r"UPDATE coordination_agents SET credential_hash.*?;\n", "", sql, flags=re.S)
    assert skipped != sql
    with pytest.raises(SystemExit, match="left a live credential"):
        seed.Docker().psql(cid, "pl_cf_mir_seed", skipped, redact=SECRET)
    # The whole transaction rolled back: the live value is still there, unrewritten.
    assert _rows(cid, "SELECT credential_hash FROM coordination_agents WHERE credential_hash IS NOT NULL") \
        == [["e" * 64]]


def test_quiet_copies_the_seed_then_quiets_only_the_copy(tmp_path):
    docker = FakeDocker(tmp_path, seed_comment="pl_cf_mir seed from b at t")
    record = seed.quiet(docker)
    done = docker.statements()
    copy = next(i for i, s in enumerate(done) if f"CREATE DATABASE {seed.QUIET_DB} TEMPLATE {seed.SEED_DB}" in s)
    quieted = next(i for i, s in enumerate(done) if "dream_state = 'acknowledged'" in s)
    assert copy < quieted
    target = [a for a, i in docker.calls if i and b"dream_state = 'acknowledged'" in i][0]
    assert target[target.index("-d") + 1] == seed.QUIET_DB  # never the seed itself
    assert record["base"] == seed.QUIET_DB and "acknowledged" in record["changes"]


def test_quiet_refuses_a_live_server(tmp_path):
    docker = FakeDocker(tmp_path, production=True, seed_comment="pl_cf_mir seed from b at t")
    with pytest.raises(seed.Refused, match="live bank's PostgreSQL"):
        seed.quiet(docker)
    assert not any("CREATE DATABASE" in s for s in docker.statements())


def test_the_quiet_copy_holds_no_backlog_and_the_seed_keeps_its_own(throwaway_pg):
    cid = throwaway_pg
    d = seed.Docker()
    d.psql(cid, "pl_cf_mir_seed", """
TRUNCATE entries, entity_proposals, edge_proposals CASCADE;
INSERT INTO entries (band, text, embedding, ts, dream_state)
  SELECT 'flat', 'note ' || g, array_fill(0.0::real, ARRAY[1024])::vector, g, s
  FROM generate_series(1, 4) g, (VALUES ('pending'), ('acknowledged')) v(s);
""")
    if not _rows(cid, "SELECT 1 FROM pg_database WHERE datname = 'pl_cf_mir_home'"):
        d.psql(cid, "pl_cf_mir_seed", "CREATE DATABASE pl_cf_mir_home;\n")
    d.psql(cid, "pl_cf_mir_seed", "COMMENT ON DATABASE pl_cf_mir_seed IS 'pl_cf_mir seed from t at 1';\n")
    # The floor around what this engine really has free, not the 8 GiB a
    # hosted runner may lack (7.7 GiB on ubuntu-latest, run 42378751062):
    # a GiB over refuses, a GiB under copies.
    free = seed.require_disk(d, cid, floor=0)
    with pytest.raises(seed.Refused, match="GiB floor"):
        seed.quiet(d, cid=cid, floor=free + 1024 ** 3)
    record = seed.quiet(d, cid=cid, floor=max(0, free - 1024 ** 3))
    assert seed.read_comment(d, cid, seed.QUIET_DB) == "quiet copy of: pl_cf_mir seed from t at 1"
    assert record["changes"]["acknowledged"] == 4
    out = d.psql(cid, seed.QUIET_DB, "SELECT dream_state, count(*) FROM entries GROUP BY 1 ORDER BY 1;\n")
    assert out.split() == ["acknowledged|8"]
    assert _rows(cid, "SELECT dream_state, count(*) FROM entries GROUP BY 1 ORDER BY 1") == [
        ["acknowledged", "4"], ["pending", "4"]]  # the seed is untouched


def test_disk_is_measured_on_the_engine_storage_the_restore_fills(tmp_path, monkeypatch):
    """The host's own disk says nothing about Docker's storage (Docker
    Desktop's sits in its VM): the floor is checked inside the engine."""
    monkeypatch.setattr(seed.shutil, "disk_usage", lambda p: type("U", (), {"free": 10 ** 13}))
    with pytest.raises(seed.Refused, match="below the 8 GiB floor"):
        seed.seed(FakeDocker(tmp_path, free=7 * 1024 ** 3), backups(tmp_path), SECRET)
    with pytest.raises(seed.Refused, match="could not measure"):
        seed.quiet(FakeDocker(tmp_path, free=None, seed_comment="x"))


def test_seed_drops_the_old_quiet_copy_and_stamps_its_provenance(tmp_path):
    docker = FakeDocker(tmp_path)
    record = seed.seed(docker, backups(tmp_path), SECRET)
    done = docker.statements()
    first = next(s for s in done if "DROP DATABASE IF EXISTS" in s)
    assert f"DROP DATABASE IF EXISTS {seed.QUIET_DB} WITH (FORCE);" in first
    stamp = next(s for s in done if f"COMMENT ON DATABASE {seed.SEED_DB}" in s)
    assert record["backup"] in stamp and record["provenance"] in stamp


def test_quiet_needs_a_stamped_seed_and_names_it_on_the_copy(tmp_path):
    with pytest.raises(seed.Refused, match="no provenance"):
        seed.quiet(FakeDocker(tmp_path, seed_comment=None))
    docker = FakeDocker(tmp_path, seed_comment="pl_cf_mir seed from b.sql.gz at t")
    record = seed.quiet(docker)
    stamp = next(s for s in docker.statements() if f"COMMENT ON DATABASE {seed.QUIET_DB}" in s)
    assert "quiet copy of: pl_cf_mir seed from b.sql.gz at t" in stamp
    assert record["copied_from_provenance"] == "pl_cf_mir seed from b.sql.gz at t"


@pytest.mark.parametrize("seed_comment,quiet_comment,ok", [
    ("pl_cf_mir seed from a at t", "quiet copy of: pl_cf_mir seed from a at t", True),
    ("pl_cf_mir seed from b at u", "quiet copy of: pl_cf_mir seed from a at t", False),  # a reseed
    ("pl_cf_mir seed from a at t", None, False),  # never made
])
def test_the_quiet_preflight_wants_a_copy_of_the_current_seed(seed_comment, quiet_comment, ok):
    if ok:
        seed.quiet_preflight(seed_comment, quiet_comment)
    else:
        with pytest.raises(seed.Refused, match="seed.py quiet"):
            seed.quiet_preflight(seed_comment, quiet_comment)


def test_curation_copies_the_seed_then_changes_only_the_copy(tmp_path):
    docker = FakeDocker(tmp_path, seed_comment="pl_cf_mir seed from b at t")
    record = seed.curation(docker)
    done = docker.statements()
    copy = next(i for i, s in enumerate(done)
                if f"CREATE DATABASE {seed.CURATION_DB} TEMPLATE {seed.SEED_DB}" in s)
    changed = next(i for i, s in enumerate(done) if "UPDATE lessons SET status = 'superseded'" in s)
    assert copy < changed
    target = [a for a, i in docker.calls if i and b"UPDATE lessons SET status = 'superseded'" in i][0]
    assert target[target.index("-d") + 1] == seed.CURATION_DB  # never the seed itself
    # The quiet copy's queues are emptied here too: curation-auto drives the judge.
    assert {"acknowledged", *seed.CURATION_KEYS} <= set(record["changes"])
    stamp = next(s for s in done if f"COMMENT ON DATABASE {seed.CURATION_DB}" in s)
    assert "curation copy of: pl_cf_mir seed from b at t" in stamp


def test_curation_refuses_a_live_server_and_an_unstamped_seed(tmp_path):
    docker = FakeDocker(tmp_path, production=True, seed_comment="pl_cf_mir seed from b at t")
    with pytest.raises(seed.Refused, match="live bank's PostgreSQL"):
        seed.curation(docker)
    assert not any("CREATE DATABASE" in s for s in docker.statements())
    with pytest.raises(seed.Refused, match="no provenance"):
        seed.curation(FakeDocker(tmp_path, seed_comment=None))


def test_seed_drops_the_old_curation_copy(tmp_path):
    docker = FakeDocker(tmp_path)
    seed.seed(docker, backups(tmp_path), SECRET)
    first = next(s for s in docker.statements() if "DROP DATABASE IF EXISTS" in s)
    assert f"DROP DATABASE IF EXISTS {seed.CURATION_DB} WITH (FORCE);" in first


@pytest.mark.parametrize("seed_comment,copy_comment,ok", [
    ("pl_cf_mir seed from a at t", "curation copy of: pl_cf_mir seed from a at t", True),
    ("pl_cf_mir seed from b at u", "curation copy of: pl_cf_mir seed from a at t", False),  # a reseed
    ("pl_cf_mir seed from a at t", "quiet copy of: pl_cf_mir seed from a at t", False),  # the other copy
    ("pl_cf_mir seed from a at t", None, False),  # never made
])
def test_the_curation_preflight_wants_a_copy_of_the_current_seed(seed_comment, copy_comment, ok):
    if ok:
        seed.curation_preflight(seed_comment, copy_comment)
    else:
        with pytest.raises(seed.Refused, match="seed.py curation"):
            seed.curation_preflight(seed_comment, copy_comment)


def test_the_curation_copy_holds_no_current_lesson_or_world_fact(throwaway_pg):
    cid = throwaway_pg
    d = seed.Docker()
    row = "'E', 'a', 'e', 'a', 'v', '{s}', 0.9, 1.0, 1.0"
    cols = "entity, attribute, entity_norm, attribute_norm, value, status, confidence, asserted_at, last_confirmed"
    d.psql(cid, "pl_cf_mir_seed",
           # A migration adds curation_judgments; the base schema here lacks it.
           "CREATE TABLE IF NOT EXISTS curation_judgments (store TEXT NOT NULL, a_key TEXT NOT NULL, "
           "b_key TEXT NOT NULL, verdict TEXT NOT NULL);\n"
           "TRUNCATE lessons, world_facts, curation_judgments, dismissed_pairs CASCADE;\n"
           "INSERT INTO curation_judgments VALUES ('lesson', 'a|x', 'b|x', 'leave');\n"
           f"INSERT INTO lessons ({cols}) VALUES ({row.format(s='current')}), ({row.format(s='superseded')});\n"
           f"INSERT INTO world_facts ({cols}) VALUES ({row.format(s='current')});\n"
           "INSERT INTO dismissed_pairs (a_norm, b_norm, dismissed_at) VALUES "
           "('lesson:a|x', 'lesson:b|x', 1), ('world:a|x', 'world:b|x', 1), ('alpha', 'beta', 1);\n"
           "INSERT INTO meta (key, value) VALUES ('curation_auto_dismissals_v1', '{}') "
           "ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value;\n")
    if not _rows(cid, "SELECT 1 FROM pg_database WHERE datname = 'pl_cf_mir_home'"):
        d.psql(cid, "pl_cf_mir_seed", "CREATE DATABASE pl_cf_mir_home;\n")
    d.psql(cid, "pl_cf_mir_seed", "COMMENT ON DATABASE pl_cf_mir_seed IS 'pl_cf_mir seed from t at 1';\n")
    record = seed.curation(d, cid=cid, floor=0)
    assert record["changes"]["lessons_superseded"] == 1
    assert record["changes"]["world_facts_superseded"] == 1
    assert record["changes"]["curation_judgments_removed"] == 1
    assert record["changes"]["curation_dismissals_removed"] == 2
    assert record["changes"]["curation_meta_removed"] == 1
    # The graph's own dismissal stays; only the curation stores' go.
    assert d.psql(cid, seed.CURATION_DB, "SELECT a_norm FROM dismissed_pairs;\n").split() == ["alpha"]
    stamped = d.psql(cid, seed.CURATION_DB, "SELECT count(*) FROM lessons WHERE superseded_at > 1e9;\n")
    assert stamped.strip() == "1"  # stamped now, not at an old time compaction takes first
    assert seed.read_comment(d, cid, seed.CURATION_DB) == "curation copy of: pl_cf_mir seed from t at 1"
    out = d.psql(cid, seed.CURATION_DB,
                 "SELECT 'l', status, superseded_at IS NOT NULL FROM lessons UNION ALL "
                 "SELECT 'w', status, superseded_at IS NOT NULL FROM world_facts;\n")
    # The current rows are superseded, stamped; the one already superseded keeps its own stamp.
    assert sorted(out.split()) == ["l|superseded|f", "l|superseded|t", "w|superseded|t"]
    assert _rows(cid, "SELECT status FROM lessons ORDER BY status") == [["current"], ["superseded"]]


def test_quiet_removes_the_automatic_decisions_a_judge_would_reconsider(tmp_path):
    """Each sweep tick the merge judge reopens a batch of decided proposals
    its automatic decisions name (review_decisions.refresh_proposal_terminals).
    On the real bank's quiet copy that reopened 8 a tick from 2,851 records,
    so the judge's queue never drained and judge-merge never settled (forced
    run, 2026-11-08). Conductor decision, extending D1."""
    docker = FakeDocker(tmp_path, seed_comment="pl_cf_mir seed from b at t")
    record = seed.quiet(docker)
    sql = next(i for a, i in docker.calls if i and b"dream_state = 'acknowledged'" in i).decode()
    assert "automatic_review_decisions_v1" in sql
    assert r"automatic\_review\_decision\_v1:%" in sql  # LIKE with the underscores literal
    assert "automatic_decisions_removed" in record["changes"]


def test_the_quiet_copy_holds_no_automatic_decision_and_the_seed_keeps_them(throwaway_pg):
    cid = throwaway_pg
    d = seed.Docker()
    # A near miss for the LIKE: an unescaped "_" would match the "X" and take it.
    keys = ("'automatic_review_decisions_v1', 'automatic_review_decision_v1:d1', "
            "'automatic_review_decision_v1:d2', 'automaticXreview_decision_v1:x', 'unrelated_key'")
    d.psql(cid, "pl_cf_mir_seed",
           f"DELETE FROM meta WHERE key IN ({keys});\n"
           "INSERT INTO meta (key, value) VALUES ('automatic_review_decisions_v1', '{\"active\": {}}'), "
           "('automatic_review_decision_v1:d1', '{}'), ('automatic_review_decision_v1:d2', '{}'), "
           "('automaticXreview_decision_v1:x', '{}'), ('unrelated_key', '1');\n")
    if not _rows(cid, "SELECT 1 FROM pg_database WHERE datname = 'pl_cf_mir_home'"):
        d.psql(cid, "pl_cf_mir_seed", "CREATE DATABASE pl_cf_mir_home;\n")
    d.psql(cid, "pl_cf_mir_seed", "COMMENT ON DATABASE pl_cf_mir_seed IS 'pl_cf_mir seed from t at 1';\n")
    record = seed.quiet(d, cid=cid, floor=0)
    assert record["changes"]["automatic_decisions_removed"] == 3
    left = d.psql(cid, seed.QUIET_DB, f"SELECT key FROM meta WHERE key IN ({keys}) ORDER BY key;\n").split()
    # Only the automatic decisions go; the near miss and the unrelated key stay.
    assert left == ["automaticXreview_decision_v1:x", "unrelated_key"]
    assert _rows(cid, f"SELECT count(*) FROM meta WHERE key IN ({keys})") == [["5"]]  # seed untouched
