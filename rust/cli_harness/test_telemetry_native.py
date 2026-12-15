"""`pseudolife-mcp telemetry report` against disposable banks.

Every bank carries the daemon's committed schema and synthetic rows only: no
real query, entry text, session or id. The fixture is small enough to count by
hand, and each expected number below is derived from it in a comment, so a
wrong query shows up as a wrong number rather than a plausible one.
"""
from __future__ import annotations

import json
import os
import subprocess
import threading
import time
from pathlib import Path

import pytest

from .rows import _bank

REPO = Path(__file__).resolve().parents[2]
REPLAY_ARTIFACT = REPO / "evals" / "results" / "serving-policy-replay-20260925-r3.json"

T0 = 1_800_000_000.0
SINCE, UNTIL = T0, T0 + 86_400.0
QUERY_SECRET = "SYNTHETIC-QUERY-TEXT-MUST-NOT-ESCAPE"
ENTRY_SECRET = "SYNTHETIC-ENTRY-TEXT-MUST-NOT-ESCAPE"
SESSION_SECRETS = {"s1": "synthetic-session-one-xyz", "s2": "synthetic-session-two-xyz",
                   "s3": "synthetic-session-three-xyz"}
def approx(value):
    """Rates are rounded to six decimals in the report."""
    return pytest.approx(value, abs=1e-6)


ZERO_VECTOR = "[" + ",".join(["0"] * 1024) + "]"


@pytest.fixture
def candidate():
    value = os.environ.get("PSEUDOLIFE_RUST_BINARY") or os.environ.get("R1_PAIR_CANDIDATE")
    if not value:
        pytest.skip("PSEUDOLIFE_RUST_BINARY is required")
    return str(Path(value).resolve())


def run(candidate, home, *args, dsn=None, extra=None, timeout=60):
    home.mkdir(exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PSEUDOLIFE_", "PG"))}
    env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home),
               LOCALAPPDATA=str(home), XDG_CONFIG_HOME=str(home),
               PATH=str(home / "no-programs"),
               PSEUDOLIFE_MCP_URL="http://127.0.0.1:1",
               PSEUDOLIFE_MCP_CONFIG=str(home / "absent.yaml"),
               PSEUDOLIFE_MCP_DATA_DIR=str(home / "absent"))
    if dsn is not None:
        env["PSEUDOLIFE_MCP_DATABASE_URL"] = dsn
    env.update(extra or {})
    return subprocess.run([candidate, "telemetry", *map(str, args)], env=env, cwd=home,
                          capture_output=True, timeout=timeout)


def records(output):
    assert output.returncode == 0, output.stderr.decode()
    lines = output.stdout.decode().splitlines()
    parsed = [json.loads(line) for line in lines]
    assert parsed[-1] == {"record": "end", "records": len(parsed)}, "report is cut short"
    out = {}
    for item in parsed:
        key = item["record"] if item["record"] != "rank" else f"rank:{item.get('bucket', 'absent')}"
        assert key not in out, f"duplicate record {key}"
        out[key] = item
    return out


def window(*extra):
    return ["report", "--since", repr(SINCE), "--until", repr(UNTIL), *extra]


def served(*rows):
    return json.dumps(list(rows))


def row(entry_id, rank=None, mult=None, comps=True):
    item = {"entry_id": entry_id, "score": 0.5, "via": "dense", "bank": "flat"}
    if rank is not None:
        item["rank"] = rank
    if mult is not None and comps:
        item["components"] = {"channel": "dense", "supersession_mult": mult}
    return item


class Seed:
    def __init__(self, conn):
        self.conn = conn

    def entry(self, entry_id, superseded_at=None):
        self.conn.execute(
            "INSERT INTO entries (id, band, text, embedding, ts, source, superseded_at) "
            "VALUES (%s, 'flat', %s, %s::vector, %s, 'test', %s)",
            (entry_id, ENTRY_SECRET, ZERO_VECTOR, T0 - 100.0, superseded_at))

    def event(self, at, session, rows, query="synthetic query", origin="search", facts=None):
        sid = SESSION_SECRETS.get(session, session)
        payload = rows if isinstance(rows, str) else json.dumps(rows)
        cur = self.conn.execute(
            "INSERT INTO retrieval_events (query_text, origin, session_id, episode_id, served, "
            "served_facts, created_at) VALUES (%s, %s, %s, NULL, %s::jsonb, %s::jsonb, %s) RETURNING id",
            (QUERY_SECRET if query == "synthetic query" else query, origin, sid, payload,
             None if facts is None else json.dumps(facts), at))
        return cur.fetchone()[0]

    def use(self, event_id, entry_id, via):
        self.conn.execute("INSERT INTO retrieval_uses (event_id, entry_id, used_via, created_at) "
                          "VALUES (%s, %s, %s, %s)", (event_id, entry_id, via, T0 + 5))

    def outcome(self, at, used_ids):
        self.conn.execute(
            "INSERT INTO outcome_signals (task, outcome, created_at, used_ids) "
            "VALUES ('synthetic task', 'success', %s, %s::jsonb)",
            (at, None if used_ids is None else json.dumps(used_ids)))

    def lesson_search(self, at, session, served_json):
        self.conn.execute(
            "INSERT INTO lesson_search_events (query_text, session_id, episode_id, served, created_at) "
            "VALUES (%s, %s, NULL, %s::jsonb, %s)",
            (QUERY_SECRET, SESSION_SECRETS.get(session, session), served_json, at))


def seed_fixture(seed):
    # Entries 101-110 exist except 105 (evicted). 102 was superseded before the
    # window's searches, 104 only after the search that served it, 107 shortly
    # before the one that served it.
    for entry_id, sup in [(101, None), (102, T0 - 5), (103, None), (104, T0 + 1000),
                          (106, None), (107, T0 + 19), (108, None), (109, None), (110, None)]:
        seed.entry(entry_id, sup)
    e1 = seed.event(T0, "s1", [row(101, 0, 1.0), row(102, 1, 0.55), row(103, 2)],
                    facts=[{"entity_norm": "a", "attribute_norm": "b", "rank": 0, "score": 0.7},
                           {"entity_norm": "c", "attribute_norm": "d", "rank": 1, "score": 0.6,
                            "contested": True}])
    e2 = seed.event(T0 + 10, "s1", [row(101, 0), row(104, 1)])
    e3 = seed.event(T0 + 20, "s2", [row(102, 0), row(103, 1), row(105, 2), row(106, 3),
                                    row(107, 4), row(108, 7)])
    seed.event(T0 + 30, "s2", [])
    seed.event(T0 + 40, None, [row(101, 0)])
    e6 = seed.event(T0 + 50, "s3", [row(109), {"score": 0.4, "rank": 1}, "garbage", row(110, 5)])
    seed.event(T0 + 60, "s3", '{"not": "an array"}')
    seed.event(T0 + 70, None, [], query="warmup probe")
    seed.event(T0 + 80, "s1", [row(101, 0)], origin="recall")
    e_end = seed.event(UNTIL, "s1", [row(101, 0)])      # `until` is exclusive
    e_before = seed.event(SINCE - 1.0, "s1", [row(101, 0)])  # before `since`
    seed.use(e1, 101, "outcome")
    seed.use(e1, 101, "get")
    seed.use(e2, 101, "outcome")
    seed.use(e2, 999, "outcome")      # credited, but no served row names it
    seed.use(e6, 109, "reinforce")
    seed.use(e_end, 101, "outcome")   # outside the window: not counted
    seed.use(e_before, 101, "outcome")
    seed.use(e3, 102, "nonsense")     # a source this version does not write
    for at, used in [
        (T0 + 1, {"credited": [101, 102], "unmatched": [900], "served_elsewhere": []}),
        (T0 + 2, None),
        (T0 + 3, {"unchecked": [1, 2, 3], "reason": "label write failed"}),
        (T0 + 4, {"credited": [], "unmatched": [], "served_elsewhere": []}),
        (T0 + 5, "garbage"),
        (T0 + 6, {"credited": [5], "unmatched": [901, 902], "served_elsewhere": [7]}),
        (SINCE - 5.0, {"credited": [], "unmatched": [1, 1, 1], "served_elsewhere": []}),
    ]:
        seed.outcome(at, used)
    seed.lesson_search(T0 + 1, "s1", served({"entity_norm": "x", "attribute_norm": "y", "rank": 0},
                                            {"entity_norm": "z", "attribute_norm": "w", "rank": 1}))
    seed.lesson_search(T0 + 2, "s1", "[]")
    seed.lesson_search(T0 + 3, None, served({"entity_norm": "x", "attribute_norm": "y", "rank": 0}))
    seed.lesson_search(T0 + 4, "s2", '"not an array"')
    seed.lesson_search(UNTIL + 1.0, "s2", "[]")


@pytest.fixture
def bank():
    name = _bank.name("pl_cf_telemetry")
    url = _bank.create(name)
    try:
        with _bank.connect(name) as conn:
            seed_fixture(Seed(conn))
            conn.commit()
        yield name, url
    finally:
        _bank.teardown(name)


@pytest.fixture
def home(tmp_path):
    return tmp_path / "home"


def test_mcp_projection_distinguishes_empty_from_unknown(candidate, bank, home):
    name, url = bank
    assert records(run(candidate, home, *window(), dsn=url))["events"]["mcp_serve"]["status"] == "absent"
    with _bank.connect(name) as conn:
        seed = Seed(conn)
        shown = {"entry_id": 102, "rank": 0, "rendered_chars": 5, "truncated": True,
                 "superseded": False, "age_seconds": 123.5}
        empty = {"version": 1, "top_k": 2, "elapsed_ms": 1.5, "entries": []}
        for observation in [empty, dict(empty, entries=[shown]), dict(empty, version=2),
                            dict(empty, entries=None), {"entries": []}, None]:
            event = seed.event(T0, "s1", [row(101, 0), row(102, 1)])
            conn.execute("UPDATE retrieval_events SET params = %s::jsonb WHERE id = %s",
                         (json.dumps({"mcp_serve": observation}), event))
    events = records(run(candidate, home, *window(), dsn=url))["events"]
    assert events["mcp_serve"] == {"status": "ok", "observed_events": 2, "empty_events": 1,
                                   "displayed_rows": 1, "unobserved_events": events["events"] - 2}
    assert events["events_empty"] == 2  # Pre-projection statistics keep their old meaning.


def test_report_counts_the_fixture_exactly(candidate, bank, home):
    name, url = bank
    before = _bank.dump(name)
    out = run(candidate, home, *window(), dsn=url)
    assert out.stderr == b""
    got = records(out)
    assert _bank.dump(name) == before, "the report changed the bank"
    meta = got["meta"]
    assert meta["window"]["since"] == SINCE and meta["window"]["until"] == UNTIL
    assert meta["window"]["days"] == 1.0
    assert "no filter" in meta["filters"] or "none" in meta["filters"]
    # events: 9 in the window (the boundary event at `since` is in, the one at
    # `until` and the one before `since` are out).
    events = got["events"]
    assert (events["status"], events["events"]) == ("ok", 9)
    assert events["events_serving_entries"] == 6      # events 1,2,3,5,6 and the recall one
    assert events["events_empty"] == 2                # an empty list and the warmup probe
    assert events["events_served_malformed"] == 1     # served is not an array
    assert events["events_without_session"] == 2
    assert events["distinct_sessions"] == 3
    assert events["warmup_probe_events"] == 1
    assert (events["origin_search"], events["origin_other"]) == (8, 1)
    assert events["served_facts"] == {"status": "ok", "events": 1, "rows": 2}
    assert events["first_event_at"] == T0 and events["last_event_at"] == T0 + 80
    # labels: five use rows in the window; events 1 and 2 carry an outcome label.
    labels = got["labels"]
    assert labels["status"] == "ok" and labels["denominator"] == "events_serving_entries"
    assert labels["events_labelled_any"] == 4
    assert labels["events_labelled_outcome"] == 2
    assert labels["events_labelled_get"] == 1
    assert labels["events_labelled_reinforce"] == 1
    assert labels["events_labelled_other"] == 1       # the unknown source on event 3
    assert labels["label_coverage_any"] == approx(4 / 6)
    assert labels["label_coverage_outcome"] == approx(2 / 6)
    assert labels["label_coverage_get"] == approx(1 / 6)
    assert labels["label_coverage_reinforce"] == approx(1 / 6)
    assert labels["label_coverage_other"] == approx(1 / 6)
    assert labels["credit_rows"] == 6
    assert labels["credited_pairs"] == 5
    assert labels["credited_pairs_outcome"] == 3
    assert labels["credited_pairs_get"] == 1
    assert labels["credited_pairs_reinforce"] == 1
    assert labels["credited_pairs_other"] == 1
    assert labels["credited_pairs_outcome_and_dereference"] == 1
    assert labels["distinct_entries_served"] == 10
    assert labels["distinct_entries_credited"] == 4
    assert labels["distinct_entries_credited_outcome"] == 2
    assert labels["entries_credited_outcome_in_multiple_events"] == 1
    assert labels["served_rows"] == 17
    assert labels["served_rows_without_entry_id"] == 2
    assert labels["credited_pairs_without_served_row"] == 1
    # rank: a labelled-denominator use rate, and a null rate where nothing was labelled.
    zero, one, two, three = (got[f"rank:{b}"] for b in ("0", "1", "2", "3"))
    assert (zero["served_rows"], zero["rows_in_outcome_labelled_events"],
            zero["outcome_credited_rows"], zero["outcome_use_rate"]) == (6, 2, 2, 1.0)
    assert (one["served_rows"], one["rows_in_outcome_labelled_events"],
            one["outcome_credited_rows"], one["outcome_use_rate"]) == (3, 2, 0, 0.0)
    assert (two["rows_in_outcome_labelled_events"], two["outcome_use_rate"]) == (1, 0.0)
    assert three["served_rows"] == 1 and three["rows_in_outcome_labelled_events"] == 0
    assert three["outcome_use_rate"] is None, "unlabelled is not unused"
    assert zero["deref_get_rows"] == 1 and zero["deref_reinforce_rows"] == 1
    assert zero["rank_from_position_rows"] == 1
    far = got["rank:4-7"]
    assert far["served_rows"] == 3 and far["rank_gap_rows"] == 2
    assert got["rank:8+"]["served_rows"] == 0 and got["rank:8+"]["outcome_use_rate"] is None
    total = got["rank:all"]
    assert (total["served_rows"], total["rows_in_outcome_labelled_events"],
            total["outcome_credited_rows"]) == (15, 5, 2)
    assert total["outcome_use_rate"] == approx(0.4)
    # used_ids: six signals in the window; a missing record is not a zero.
    used = got["used_ids"]
    assert used["status"] == "ok" and used["signals"] == 6
    assert used["signals_without_record"] == 1
    assert used["signals_unchecked"] == 1 and used["ids_unchecked"] == 3
    assert used["signals_with_record"] == 3
    assert used["signals_unrecognised"] == 1
    assert (used["ids_credited"], used["ids_unmatched"], used["ids_served_elsewhere"]) == (3, 3, 1)
    assert used["signals_with_unmatched"] == 2
    assert used["unmatched_share"] == approx(3 / 7)
    # lessons.
    lessons = got["lessons"]
    assert lessons["status"] == "ok" and lessons["searches"] == 4
    assert (lessons["searches_without_session"], lessons["distinct_sessions"]) == (1, 2)
    assert lessons["searches_served_nothing"] == 1
    assert lessons["searches_served_malformed"] == 1
    assert lessons["lessons_served"] == 3
    assert lessons["use_signal"] == "absent"
    # stale: two rows carry the logged multiplier (one below 1); of the other
    # thirteen, 105 is gone, and 102 and 107 were superseded before they were served.
    stale = got["stale"]
    assert stale["status"] == "ok" and stale["served_rows"] == 15
    assert stale["observed"] == {"rows": 2, "stale_rows": 1, "stale_rate": 0.5,
                                 "events_with_stale_row": 1}
    assert stale["proxy"] == {"rows": 12, "stale_rows": 2, "stale_rate": approx(2 / 12)}
    assert stale["unresolved_rows"] == 1
    assert stale["approximate_stale_rate"] == approx(3 / 14)
    # the retention window of each table, whole table.
    assert got["meta"]["log"]["retrieval_events"] == {"earliest": SINCE - 1.0, "latest": UNTIL}


def test_report_never_carries_text_ids_or_sessions(candidate, bank, home):
    _, url = bank
    out = run(candidate, home, *window(), dsn=url)
    text = out.stdout.decode() + out.stderr.decode()
    assert out.returncode == 0
    for secret in [QUERY_SECRET, ENTRY_SECRET, *SESSION_SECRETS.values(), "synthetic task"]:
        assert secret not in text
    forbidden = {"entry_id", "session_id", "episode_id", "query_text", "text", "principal",
                 "project", "task", "ids", "event_id"}
    for line in text.splitlines():
        stack = [json.loads(line)]
        while stack:
            node = stack.pop()
            if isinstance(node, dict):
                assert not forbidden & node.keys(), node
                stack.extend(node.values())
            elif isinstance(node, list):
                stack.extend(node)


def test_out_file_matches_stdout_and_is_never_replaced(candidate, bank, home):
    name, url = bank
    target = home / "report.jsonl"
    home.mkdir()
    first = run(candidate, home, *window("--out", target), dsn=url)
    assert first.returncode == 0 and first.stdout == b""
    written = target.read_bytes()
    stdout = run(candidate, home, *window(), dsn=url).stdout
    drop_time = lambda raw: [{k: v for k, v in json.loads(line).items() if k != "generated_at"
                              and k != "generated_at_utc"} for line in raw.decode().splitlines()]
    assert drop_time(written) == drop_time(stdout)
    again = run(candidate, home, *window("--out", target), dsn=url)
    assert again.returncode == 2
    assert b"exists" in again.stderr and b"unused --out path" in again.stderr
    assert target.read_bytes() == written
    missing = run(candidate, home, *window("--out", home / "nope" / "r.jsonl"), dsn=url)
    assert missing.returncode == 2 and b"parent directory" in missing.stderr
    assert sorted(p.name for p in home.iterdir() if p.name.startswith(".")) == []


@pytest.mark.parametrize("args,needle", [
    (["report", "--since", str(T0), "--until", str(T0)], "--since must be before --until"),
    (["report", "--since", "0", "--until", str(T0)], "at most 366 days"),
    (["stats"], "invalid choice"),
    (["report", "--nope"], "unrecognized arguments"),
])
def test_usage_errors_name_the_fix_and_touch_nothing(candidate, bank, home, args, needle):
    name, url = bank
    before = _bank.dump(name)
    out = run(candidate, home, *args, dsn=url)
    assert out.returncode == 2 and out.stdout == b""
    assert needle in out.stderr.decode()
    assert _bank.dump(name) == before


def test_an_option_is_never_taken_as_the_output_file(candidate, bank, home):
    _, url = bank
    home.mkdir()
    out = run(candidate, home, *window("--out", "--help"), dsn=url)
    assert out.returncode == 2 and out.stdout == b""
    assert b"argument --out: expected one argument" in out.stderr
    assert not (home / "--help").exists()


def test_a_database_that_is_not_a_bank_is_refused_not_reported_empty(candidate, home):
    name = _bank.name("pl_cf_telemetry_notbank")
    url = _bank.create(name, schema=False)
    try:
        out = run(candidate, home, *window(), dsn=url)
    finally:
        _bank.teardown(name)
    assert out.returncode == 2 and out.stdout == b""
    assert b"not a Pseudolife bank" in out.stderr


FAKE_DOCKER = """#!/bin/bash
case "$1" in
  inspect) case "$*" in *Running*) echo true;; *) echo rust;; esac; exit 0;;
  exec)
    shift
    while [ "$#" -gt 0 ] && [ "$1" != "pseudolife-mcp" ]; do shift; done
    shift
    case "$FAKE_MODE" in
      old) echo "unknown mode 'telemetry'; see: pseudolife-mcp --help" >&2; exit 2;;
      broken) echo "Error response from daemon: container is restarting" >&2; exit 1;;
      cut) echo '{"record":"meta"}'; exit 0;;
    esac
    PSEUDOLIFE_DAEMON_EXEC=1 PSEUDOLIFE_MCP_DATABASE_URL="$FAKE_DB" exec "$FAKE_CANDIDATE" "$@";;
esac
exit 64
"""


def container(candidate, home, url, mode, *args):
    """The command with no database URL, run through a fake `docker` that executes the
    same binary the way the daemon image would, with the bank URL only inside."""
    home.mkdir(exist_ok=True)
    script = home / "fake-docker"
    script.write_text(FAKE_DOCKER, encoding="utf-8")
    script.chmod(0o755)
    return run(candidate, home, *args, extra={
        "PSEUDOLIFE_DOCKER": str(script), "FAKE_DB": url, "FAKE_MODE": mode,
        "FAKE_CANDIDATE": candidate})


@pytest.mark.skipif(os.name == "nt", reason="the fake docker is a shell script")
def test_container_route_writes_the_same_report_whole_or_not_at_all(candidate, bank, home):
    _, url = bank
    target = home / "container.jsonl"
    done = container(candidate, home, url, "ok", *window("--out", target))
    assert done.returncode == 0 and done.stdout == b""
    assert b"running it inside the pseudolife-mcp-daemon container" in done.stderr
    direct = run(candidate, home, *window(), dsn=url).stdout

    def stable(raw):
        return [{k: v for k, v in json.loads(line).items() if not k.startswith("generated_at")}
                for line in raw.decode().splitlines()]
    assert stable(target.read_bytes()) == stable(direct)
    assert not [p for p in home.iterdir() if p.name.startswith(".")]
    again = container(candidate, home, url, "ok", *window("--out", target))
    assert again.returncode == 2 and b"unused --out path" in again.stderr
    on_stdout = container(candidate, home, url, "ok", *window())
    assert on_stdout.returncode == 0 and stable(on_stdout.stdout) == stable(direct)


@pytest.mark.skipif(os.name == "nt", reason="the fake docker is a shell script")
def test_container_route_reads_a_window_before_1970_through_the_real_inner_parser(
        candidate, bank, home):
    """A negative bound is forwarded joined (`--since=-86400.0`); sent as two tokens
    the inner command's own parser refuses it, so this runs the real inner command."""
    name, url = bank
    with _bank.connect(name) as conn:
        seed = Seed(conn)
        seed.event(-3600.0, "s1", [row(101, 0)])       # inside the window
        seed.event(-90_000.0, "s1", [row(101, 0)])     # before it
        conn.commit()
    pre = ["report", "--since=-86400", "--until=86400"]
    target = home / "before-1970.jsonl"
    done = container(candidate, home, url, "ok", *pre, "--out", target)
    assert done.returncode == 0, done.stderr.decode()
    assert b"expected one argument" not in done.stderr
    direct = run(candidate, home, *pre, dsn=url)

    def stable(raw):
        return [{k: v for k, v in json.loads(line).items() if not k.startswith("generated_at")}
                for line in raw.decode().splitlines()]
    got = stable(target.read_bytes())
    assert got == stable(direct.stdout)
    meta = got[0]["window"]
    assert (meta["since"], meta["until"]) == (-86_400.0, 86_400.0)
    assert (meta["since_utc"], meta["until_utc"]) == ("1969-12-31T00:00:00Z", "1970-01-02T00:00:00Z")
    assert next(r for r in got if r["record"] == "events")["events"] == 1


@pytest.mark.skipif(os.name == "nt", reason="the fake docker is a shell script")
@pytest.mark.parametrize("mode,needle,absent", [
    ("old", b"predates this command", b"container is restarting"),
    ("broken", b"container is restarting", b"update the daemon"),
    ("cut", b"end record", b"update the daemon"),
])
def test_container_route_failures_name_their_cause_and_leave_nothing(
        candidate, bank, home, mode, needle, absent):
    _, url = bank
    target = home / "failed.jsonl"
    out = container(candidate, home, url, mode, *window("--out", target))
    assert out.returncode == 2 and out.stdout == b""
    assert needle in out.stderr and absent not in out.stderr
    assert not target.exists()
    assert not [p for p in home.iterdir() if p.name.startswith(".")]


def test_no_bank_configured_says_how_to_point_at_one(candidate, home):
    out = run(candidate, home, *window())
    assert out.returncode == 2 and out.stdout == b""
    assert b"PSEUDOLIFE_MCP_DATABASE_URL" in out.stderr


def test_bad_database_url_never_echoes_the_credential(candidate, home):
    secret = "synthetic-password-must-not-escape"
    out = run(candidate, home, *window(),
              dsn=f"postgresql://user:{secret}@127.0.0.1:1/none?sslmode=disable")
    assert out.returncode == 2 and out.stdout == b""
    assert secret.encode() not in out.stderr and b"connection failed" in out.stderr


def test_old_schema_reports_missing_not_zero(candidate, bank, home):
    name, url = bank
    with _bank.connect(name, autocommit=True) as conn:
        conn.execute("DROP TABLE lesson_search_events")
        conn.execute("ALTER TABLE outcome_signals DROP COLUMN used_ids")
        conn.execute("ALTER TABLE retrieval_events DROP COLUMN served_facts")
        conn.execute("ALTER TABLE retrieval_events DROP COLUMN params")
        conn.execute("DROP TABLE retrieval_uses")
    got = records(run(candidate, home, *window(), dsn=url))
    assert got["events"]["events"] == 9
    assert got["events"]["served_facts"]["status"] == "absent"
    assert got["events"]["mcp_serve"]["status"] == "absent"
    for name_, key in [("lessons", "lessons"), ("used_ids", "used_ids"), ("labels", "labels")]:
        assert got[key]["status"] == "absent" and got[key]["reason"], name_
        assert set(got[key]) == {"record", "status", "reason"}, "an absent section carries no numbers"
    assert got["rank:absent"]["status"] == "absent"
    assert got["stale"]["status"] == "ok"
    for table in ("retrieval_events", "outcome_signals"):
        assert got["meta"]["log"][table]["earliest"] is not None
    assert got["meta"]["log"]["lesson_search_events"] is None


def test_empty_window_is_zero_events_with_null_rates(candidate, bank, home):
    _, url = bank
    out = run(candidate, home, "report", "--since", str(T0 + 10 * 86400), "--until",
              str(T0 + 11 * 86400), dsn=url)
    got = records(out)
    assert got["events"]["events"] == 0 and got["events"]["first_event_at"] is None
    assert got["labels"]["label_coverage_any"] is None
    assert got["rank:all"]["served_rows"] == 0 and got["rank:all"]["outcome_use_rate"] is None
    assert got["used_ids"]["unmatched_share"] is None
    assert got["stale"]["approximate_stale_rate"] is None


def test_a_table_locked_by_another_session_fails_cleanly(candidate, bank, home):
    name, url = bank
    out = home / "locked.jsonl"
    with _bank.connect(name) as blocker:
        blocker.execute("LOCK TABLE retrieval_events IN ACCESS EXCLUSIVE MODE")
        started = time.monotonic()
        failed = run(candidate, home, *window("--out", out), dsn=url, timeout=60)
        waited = time.monotonic() - started
        blocker.rollback()
    assert failed.returncode == 2 and failed.stdout == b""
    assert b"locked by another session" in failed.stderr and b"rerun" in failed.stderr
    assert waited < 30, "the lock wait must be bounded"
    assert not out.exists()
    assert not [p for p in home.iterdir() if p.name.startswith(".")]
    # the next ordinary run succeeds: nothing was left half-done.
    assert records(run(candidate, home, *window(), dsn=url))["events"]["events"] == 9


def test_a_dropped_connection_mid_read_leaves_no_output(candidate, bank, home):
    from rust.harness_support.database_guard import assert_disposable_database
    name, url = bank
    out = home / "dropped.jsonl"
    with _bank.connect(name) as blocker, _bank.connect(name, autocommit=True) as killer:
        assert_disposable_database(killer)  # before the backend is terminated
        blocker.execute("LOCK TABLE retrieval_events IN ACCESS EXCLUSIVE MODE")
        result = {}
        thread = threading.Thread(target=lambda: result.update(
            out=run(candidate, home, *window("--out", out), dsn=url, timeout=60)))
        thread.start()
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            killed = killer.execute(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = %s "
                "AND pid <> pg_backend_pid() AND wait_event_type = 'Lock'", (name,)).fetchall()
            if killed:
                break
            time.sleep(0.2)
        thread.join(timeout=60)
        blocker.rollback()
    failed = result["out"]
    assert failed.returncode == 2 and failed.stdout == b""
    assert b"dropped" in failed.stderr or b"connection" in failed.stderr
    assert not out.exists()
    assert not [p for p in home.iterdir() if p.name.startswith(".")]


def test_concurrent_writes_cannot_make_sections_disagree(candidate, bank, home):
    name, url = bank
    stop = threading.Event()

    def writer():
        with _bank.connect(name, autocommit=True) as conn:
            seed = Seed(conn)
            at = T0 + 100.0
            while not stop.is_set():
                event = seed.event(at, "s1", [row(101, 0), row(102, 1)])
                seed.use(event, 101, "outcome")
                at += 0.001

    thread = threading.Thread(target=writer)
    thread.start()
    try:
        for _ in range(8):
            got = records(run(candidate, home, *window(), dsn=url))
            events, labels = got["events"], got["labels"]
            assert labels["denominator_events"] == events["events_serving_entries"]
            assert labels["events_labelled_any"] <= events["events_serving_entries"]
            assert labels["served_rows"] - labels["served_rows_without_entry_id"] == \
                got["rank:all"]["served_rows"] == got["stale"]["served_rows"]
            assert events["events"] == events["events_serving_entries"] + events["events_empty"] \
                + events["events_served_malformed"]
            assert got["rank:all"]["served_rows"] == sum(
                got[f"rank:{b}"]["served_rows"] for b in ("0", "1", "2", "3", "4-7", "8+"))
    finally:
        stop.set()
        thread.join()


def test_replay_shaped_corpus_matches_the_artifacts_unfiltered_totals(candidate, home):
    """The 25 September replay logged 1,242 events in its window, of which its five
    filters kept 1,072 (387 labelled). This rebuilds that *shape* from the artifact's
    own aggregate counts on synthetic rows and checks the unfiltered totals the report
    can reproduce. It does not, and cannot, reproduce 387 of 1,072: that needs the
    original rows and a hand-listed review exclusion that is bank-specific.
    """
    artifact = json.loads(REPLAY_ARTIFACT.read_text(encoding="utf-8"))
    f = artifact["filter"]
    dropped = ["warmup", "no_session", "probe_session", "recall_burst", "review_2026_09_23"]
    assert f["events_in_window"] - sum(f[f"dropped_{d}"] for d in dropped) == f["agent_events"]
    unfiltered_labelled = artifact["labels"]["labelled_events"] + sum(
        f[f"dropped_{d}_labelled"] for d in dropped)
    assert (f["events_in_window"], unfiltered_labelled) == (1242, 408)
    name = _bank.name("pl_cf_telemetry_replay")
    url = _bank.create(name)
    try:
        with _bank.connect(name) as conn:
            seed = Seed(conn)
            for entry_id in range(1, 41):
                seed.entry(entry_id)
            ids = []
            for i in range(f["events_in_window"]):
                rows = [row(1 + (i * 4 + k) % 40, k) for k in range(4)]
                ids.append(seed.event(T0 + i, f"s{i % 7}" if i % 5 else None, rows))
            for i in range(unfiltered_labelled):
                seed.use(ids[i], 1 + (i * 4) % 40, "outcome")
            conn.commit()
        got = records(run(candidate, home, "report", "--since", str(T0), "--until",
                          str(T0 + f["events_in_window"] + 1), dsn=url))
    finally:
        _bank.teardown(name)
    assert got["events"]["events"] == 1242
    assert got["labels"]["events_labelled_outcome"] == 408
    assert got["labels"]["label_coverage_outcome"] == approx(408 / 1242)
    assert "agent_events" not in json.dumps(got), "no filtered stratum is claimed"
