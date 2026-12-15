"""Numeric comparison and run ownership without starting real daemons."""
import argparse
import copy
import importlib
import json
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import pytest


def test_tls_proof_isolates_libpq_default_certificate_files(monkeypatch, tmp_path):
    from contextlib import contextmanager
    import os
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parent))
    tls = importlib.import_module("pg_tls")
    ambient = tmp_path / "ambient"
    (ambient / ".postgresql").mkdir(parents=True)
    (ambient / ".postgresql/root.crt").write_text("unrelated certificate")
    monkeypatch.setenv("HOME", str(ambient))
    root = tmp_path / "proof"
    root.mkdir()
    monkeypatch.setattr(tls, "certificates", lambda root: None)

    class Checked(Exception):
        pass

    @contextmanager
    def inspect_before_connect(*args):
        isolated = Path(os.environ["HOME"])
        assert isolated != ambient
        assert isolated.is_dir()
        assert not (isolated / ".postgresql/root.crt").exists()
        raise Checked
        yield  # context manager; stop before opening any socket or process

    monkeypatch.setattr(tls, "server", inspect_before_connect)
    with pytest.raises(Checked):
        tls.compare([], "unused", root, tmp_path, True)


@pytest.fixture
def harness(monkeypatch, tmp_path):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parent))
    import pgdisposable as pg
    from rust.cli_harness.run_names import RunNames
    h = importlib.import_module("w2e")
    monkeypatch.setattr(pg, "NAMES", RunNames())
    # A driver's main() takes the real database turn when this host's marker
    # exists; no unit test here may reach it.
    for module in (h, h.w1a, importlib.import_module("w2e_shutdown")):
        monkeypatch.setattr(module, "_DATABASE_TURN_MARKER", tmp_path / "no-database-turn")
    return h


class FixtureFailure(RuntimeError):
    pass


@pytest.mark.parametrize("name", ["cortex-auto-promote", "cortex-auto-promote-set",
                                  "cortex-auto-promote-confidence", "cortex-auto-promote-disabled",
                                  "cortex-auto-promote-eligibility"])
def test_auto_promotion_recordings_declare_their_live_replay_requirements(harness, monkeypatch,
                                                                        tmp_path, name):
    # Full body evidence selects these registered scenarios. Their oracle
    # recordings are retained, but seeded/restarting cases require both daemons.
    golden = json.loads((harness.GOLDENS / f"{name}.json").read_text(encoding="utf-8"))
    assert golden["scenario"] == name
    monkeypatch.setattr(harness.pg, "create", lambda *a, **kw: pytest.fail("unsafe replay"))
    result = harness.run_golden(name, tmp_path / "daemon", tmp_path, {}, [])
    assert result["skipped"]
    assert result["steps"] == []


def test_auto_promotion_recordings_exercise_rejected_slot_bearing_stores(harness):
    rejected = {}
    for path in harness.GOLDENS.glob("cortex-auto-promote*.json"):
        for step in json.loads(path.read_text(encoding="utf-8"))["steps"]:
            op = step["op"]
            if op.get("name") == "memory_store":
                answer = step.get("python", {}).get("value", {})
                if answer.get("stored") is False:
                    rejected.setdefault(answer.get("reason"), []).append((op, answer))
    assert any(answer["cortex_promoted"] > 0
               for _, answer in rejected.get("below_surprise_threshold", []))
    assert any("my editor is" in op["args"]["text"] and answer["cortex_promoted"] == 0
               for op, answer in rejected.get("filtered_meta", []))


@pytest.mark.parametrize("python_embedding,rust_embedding", [
    ([1.0, 0.0], [1.0]), ([1.0], [1.0, 0.0]),
    ([], [1.0]), ([1.0], []), (None, [1.0]), ([1.0], None),
])
@pytest.mark.parametrize("calibrate", [False, True])
def test_embedding_shape_mismatch_is_a_difference(harness, python_embedding, rust_embedding,
                                                 calibrate):
    tolerance = {} if calibrate else json.loads(
        harness.TOLERANCE_FILE.read_text(encoding="utf-8"))
    stats = {}
    differences = harness.compare_numeric(
        {1: {"embedding": python_embedding, "surprise": None}},
        {1: {"embedding": rust_embedding, "surprise": None}}, tolerance, stats)
    assert len(differences) == 1 and "entries[1].embedding" in differences[0]
    assert not stats  # No tolerance statistics from incompatible shapes.


def test_tokenized_embeddings_still_report_dimension_mismatch(harness):
    def state(embedding):
        return {"rows": {"public.entries": {
            "columns": ["id", "embedding", "surprise"],
            "rows": [[1, embedding, None]],
        }}}

    python, rust = state("[1.0,0.0]"), state("[1.0]")
    a, b = harness.extract_numeric(python), harness.extract_numeric(rust)
    assert python == rust  # The separate numeric comparison owns this check.
    assert "length" in harness.compare_numeric(a, b, {}, {})[0]


@pytest.mark.parametrize("driver", ["w2e", "w2e_shutdown"])
def test_overlapping_invocations_preserve_each_others_homes(harness, monkeypatch, tmp_path, driver):
    module = importlib.import_module(driver)
    arguments = [driver, *(["live", "--only", "store-defaults"] if driver == "w2e" else []),
                 "--rust-bin", "candidate", "--out", str(tmp_path / "result.json")]
    monkeypatch.setattr(sys, "argv", arguments)
    monkeypatch.setattr(harness.daemons, "scratch_root", lambda: tmp_path)
    roots = []

    def overlap(*args, **kwargs):
        root = args[2] if driver == "w2e" else args[1]
        roots.append(root)
        marker = harness.daemons.make_home(root, "same-scenario", None) / f"run-{len(roots)}"
        marker.write_text("owned evidence", encoding="utf-8")
        if len(roots) == 1:
            with pytest.raises(FixtureFailure, match="after home creation"):
                module.main()
            assert marker.read_text(encoding="utf-8") == "owned evidence"
        raise FixtureFailure("after home creation")

    if driver == "w2e":
        monkeypatch.setattr(harness, "run_scenario", overlap)
    else:
        monkeypatch.setattr(module, "prepare_template", lambda owned: None)
        monkeypatch.setattr(module, "run_arm", overlap)
    with pytest.raises(FixtureFailure, match="after home creation"):
        module.main()
    assert len(set(roots)) == 2
    assert all(root.parent == tmp_path for root in roots)
    assert (roots[1] / "same-scenario" / "run-2").read_text(encoding="utf-8") == "owned evidence"


@pytest.mark.parametrize("driver", ["w2e", "w2e_shutdown"])
def test_relative_binary_is_resolved_before_provisioning(harness, monkeypatch, tmp_path, driver):
    module = importlib.import_module(driver)
    monkeypatch.chdir(tmp_path)
    arguments = [driver, *(["live"] if driver == "w2e" else []),
                 "--rust-bin", "candidate", "--out", "result.json"]
    monkeypatch.setattr(sys, "argv", arguments)
    seen = []
    parse = argparse.ArgumentParser.parse_args

    def capture(parser, *args, **kwargs):
        value = parse(parser, *args, **kwargs)
        seen.append(value)
        return value

    def stop(*args, **kwargs):
        raise FixtureFailure("before provisioning")

    monkeypatch.setattr(argparse.ArgumentParser, "parse_args", capture)
    monkeypatch.setattr(harness.daemons, "scratch_root", lambda: tmp_path)
    monkeypatch.setattr(harness, "run_scenario", stop)
    if driver == "w2e_shutdown":
        monkeypatch.setattr(module, "prepare_template", stop)
    with pytest.raises(FixtureFailure, match="before provisioning"):
        module.main()
    assert seen[0].rust_bin == tmp_path / "candidate"


ENTRY_COLUMNS = ["id", "band", "text", "embedding", "surprise", "ts", "access_count", "source",
                 "superseded_at", "superseded_by_text", "last_logical_turn", "episode_id",
                 "episode_title", "tags", "slots", "authority", "distortion_tolerance",
                 "dream_state", "reinforcements", "explicit_reinforcements"]
EVENT_COLUMNS = ["id", "query_text", "origin", "session_id", "episode_id", "served",
                 "created_at", "params", "served_facts"]


def _vector_text(vector):
    return "[" + ",".join(repr(round(value, 8)) for value in vector) + "]"


def _bank():
    """A dump of an empty bank in the columns the native daemon writes."""
    return {"catalog": {"sequences": [["public", "entries_id_seq", "bigint", 1, 1, None],
                                      ["public", "retrieval_events_id_seq", "bigint", 1, 1, 2]]},
            "rows": {"public.entries": {"columns": list(ENTRY_COLUMNS), "rows": []},
                     "public.retrieval_events": {"columns": list(EVENT_COLUMNS), "rows": []},
                     "public.meta": {"columns": ["key", "value"],
                                     "rows": [["writer_lease_epoch", 2]]}}}


def _stored(state, entry_id, text, *, source="agent", tags=(), ts=10.0, surprise=1.0, **changes):
    """``state`` plus the row a correct store of ``text`` writes."""
    from embedding_fixture import mean_unit_vector
    import copy
    state = copy.deepcopy(state)
    row = {"id": entry_id, "band": "flat", "text": text,
           "embedding": _vector_text(mean_unit_vector(text)), "surprise": surprise, "ts": ts,
           "access_count": 0, "source": source, "superseded_at": None, "superseded_by_text": None,
           "last_logical_turn": None, "episode_id": None, "episode_title": None,
           "tags": list(tags), "slots": [], "authority": None, "distortion_tolerance": None,
           "dream_state": "pending", "reinforcements": 0, "explicit_reinforcements": 0}
    row.update(changes)
    state["rows"]["public.entries"]["rows"].append([row[c] for c in ENTRY_COLUMNS])
    state["catalog"]["sequences"][0][5] = entry_id
    return state


@pytest.mark.parametrize("change, expected", [
    (None, None),
    ("lost", "did not survive shutdown exactly once"),
    ("extra-sequence", "/catalog/sequences"),
    ("clock", "clock outside the store's window"),
    ("vector", "differs from the offline fixture's vector"),
    ("empty-vector", "embedding is not a vector"),
    ("surprise", "surprise 0.5, expected 1.0"),
    ("authority", "/rows/public.entries/rows"),
    ("episode-title", "/rows/public.entries/rows"),
    ("extra-row", "/rows/public.entries/rows"),
    ("restart-rewrite", "after restart:"),
])
def test_shutdown_store_is_held_to_its_whole_expected_row(harness, change, expected):
    import copy
    from embedding_fixture import mean_unit_vector
    from w2e_shutdown import TEXT, durable_diffs

    before = _bank()
    changes = {"source": "fixture"}
    if change == "clock":
        changes["ts"] = 3.0
    elif change == "vector":
        changes["embedding"] = _vector_text([0.6, -0.8] + [0.0] * 1022)
    elif change == "empty-vector":
        changes["embedding"] = ""
    elif change == "surprise":
        changes["surprise"] = 0.5
    elif change == "authority":
        changes["authority"] = "directive"
    elif change == "episode-title":
        changes["episode_title"] = "shutdown"
    stopped = before if change == "lost" else _stored(before, 1, TEXT, **changes)
    if change == "extra-sequence":
        stopped["catalog"]["sequences"][0][5] = 2
    if change == "extra-row":
        stopped = _stored(stopped, 2, "A second copy of the store.", source="fixture")
    restarted = copy.deepcopy(stopped)
    restarted["rows"]["public.meta"]["rows"][0][1] = 3
    if change == "restart-rewrite":
        restarted["rows"]["public.entries"]["rows"][0][ENTRY_COLUMNS.index("access_count")] = 1
    differences = durable_diffs(before, stopped, restarted, TEXT, (9.0, 11.0),
                                surprise=1.0, vector=mean_unit_vector(TEXT))
    if expected is None:
        assert differences == []
    else:
        assert any(expected in difference for difference in differences), differences


def test_fixture_surprises_follow_the_fixture_vectors(harness):
    # "cache" is the one in-vocabulary word (an even id, +3) among eight
    # pieces whose other seven are [UNK] (-3): mean (4, -2.25), against the
    # all-[UNK] direction (4, -3): 1 - 22.75 / (sqrt(21.0625) * 5).
    first, second, third = harness.fixture_surprises([
        "The counters note about the build cache.",
        "The counters note about the token rotation.",
        "The counters note after the restart."])
    assert first == 1.0
    assert abs(second - (1 - 22.75 / (21.0625 ** 0.5 * 5))) < 1e-12
    assert abs(second - 0.0085828265) < 1e-9
    assert third == 0.0


@pytest.mark.parametrize("change", [None, "vocabulary", "dimension", "pooling", "missing"])
def test_offline_fixture_model_is_recognised_only_from_its_files(harness, tmp_path, change):
    # The two files embedding_fixture.create writes for the 1,024-wide graph.
    model = tmp_path / "model"
    (model / "1_Pooling").mkdir(parents=True)
    config = {"model_type": "bert", "hidden_size": 1024, "vocab_size": 9}
    pooling = {"word_embedding_dimension": 1024, "pooling_mode_mean_tokens": True,
               "pooling_mode_lasttoken": False}
    if change == "vocabulary":
        config["vocab_size"] = 151669
    elif change == "dimension":
        config["hidden_size"] = 4
    elif change == "pooling":
        pooling.update(pooling_mode_mean_tokens=False, pooling_mode_lasttoken=True)
    (model / "config.json").write_text(json.dumps(config), encoding="utf-8")
    if change != "missing":
        (model / "1_Pooling/config.json").write_text(json.dumps(pooling), encoding="utf-8")
    env = {"PSEUDOLIFE_DAEMON_ONNX_DIR": str(model)}
    assert harness.offline_fixture_model(env) is (change is None)
    assert not harness.offline_fixture_model({})


def _searched(state, event_id, query, served, params, created_at=10.5):
    import copy
    state = copy.deepcopy(state)
    row = {"id": event_id, "query_text": query, "origin": "search", "session_id": None,
           "episode_id": None, "served": served, "created_at": created_at, "params": params,
           "served_facts": None}
    state["rows"]["public.retrieval_events"]["rows"].append([row[c] for c in EVENT_COLUMNS])
    state["catalog"]["sequences"][1][5] = event_id
    return state


@pytest.mark.parametrize("change, expected", [
    (None, None),
    ("rank", "/rows/public.retrieval_events/rows"),
    ("score", "/rows/public.retrieval_events/rows"),
    ("dense", "dense"),
    ("bm25", "/rows/public.retrieval_events/rows"),
    ("surprise", "/rows/public.retrieval_events/rows"),
    ("params", "/rows/public.retrieval_events/rows"),
    ("projection", "/rows/public.retrieval_events/rows"),
    ("missing-projection", "missing MCP projection"),
    ("age", "projection age outside"),
    ("elapsed", "projection elapsed time outside"),
    ("clock", "clock outside the search's window"),
    ("extra-event", "/rows/public.retrieval_events/rows"),
    ("unlogged", "did not log retrieval event 3"),
    ("entry-rewrite", "/rows/public.entries/rows"),
])
def test_restart_search_is_pinned_to_the_fixture_ranking(harness, change, expected):
    import copy
    import w2e_clean_state as clean

    first, second = harness.RESTART_TEXTS
    before = _stored(_stored(_bank(), 1, first), 2, second, surprise=0.0, ts=10.1)
    op = harness.tool("memory_search", query=harness.RESTART_QUERY, top_k=2, verbose=True)
    want = harness.fixture_search_expectation("search-after-restart", op,
                                              {first: (1, 1.0), second: (2, 0.0)})
    # The fixture's literal ranking: equal dense scores, BM25 decides.
    assert [(row["entry_id"], row["score"]) for row in want["served"]] == [(1, 1.3), (2, 1.0)]
    served = copy.deepcopy(want["served"])
    params = copy.deepcopy(want["params"])
    params["mcp_serve"] = {
        "version": 1, "top_k": 2, "elapsed_ms": 12.5,
        "entries": [{"entry_id": i + 1, "rank": i, "rendered_chars": len(text),
                     "truncated": False, "superseded": False, "age_seconds": 0.5 - i / 10}
                    for i, text in enumerate((first, second))],
    }
    for row in served:
        row["components"]["dense"] = 0.99999994  # the daemon's f32 cosine
    if change == "rank":
        served.reverse()
    elif change == "score":
        served[0]["score"] = 1.2
    elif change == "dense":
        served[1]["components"]["dense"] = 0.9
    elif change == "bm25":
        served[1]["components"]["bm25"] = 0.2
    elif change == "surprise":
        served[0]["components"]["surprise"] = 0.5
    elif change == "params":
        params["min_score"] = 0.1
    elif change == "projection":
        params["mcp_serve"]["entries"][0]["rank"] = 1
    elif change == "missing-projection":
        del params["mcp_serve"]
    elif change == "age":
        params["mcp_serve"]["entries"][1]["age_seconds"] = 10
    elif change == "elapsed":
        params["mcp_serve"]["elapsed_ms"] = 1000
    after = before if change == "unlogged" else _searched(
        before, 3, harness.RESTART_QUERY, served, params,
        created_at=99.0 if change == "clock" else 10.5)
    if change == "extra-event":
        after = _searched(after, 4, harness.RESTART_QUERY, served, params)
    if change == "entry-rewrite":
        after = copy.deepcopy(after)
        after["rows"]["public.entries"]["rows"][0][ENTRY_COLUMNS.index("access_count")] = 1
    differences = clean.search_diffs(before, after, query=harness.RESTART_QUERY,
                                     window=(10.2, 11.0), expected=want)
    if expected is None:
        assert differences == []
    else:
        assert any(expected in difference for difference in differences), differences


@pytest.mark.parametrize("change, expected", [
    (None, None),
    ("unflushed", "/rows/public.entries/rows"),
    ("rewritten-counter", "/rows/public.entries/rows"),
    ("extra-row", "/rows/public.entries/rows"),
    ("extra-event", "/rows/public.retrieval_events/rows"),
])
def test_graceful_stop_writes_only_the_served_access_counts(harness, change, expected):
    import copy
    import w2e_clean_state as clean

    first, second = harness.RESTART_TEXTS
    before = _stored(_stored(_bank(), 1, first), 2, second, surprise=0.0, ts=10.1)
    stopped = copy.deepcopy(before)
    rows = stopped["rows"]["public.entries"]["rows"]
    count = ENTRY_COLUMNS.index("access_count")
    if change != "unflushed":
        rows[0][count] = 1
    if change == "rewritten-counter":
        rows[1][count] = 1
    if change == "extra-row":
        stopped = _stored(stopped, 3, "A note the exit flush must not write.")
    if change == "extra-event":
        stopped = _searched(stopped, 3, "unasked", [], {})
    differences = clean.stop_diffs(before, stopped, {1: 1})
    if expected is None:
        assert differences == []
    else:
        assert any(expected in difference for difference in differences), differences


@pytest.mark.parametrize("change, expected", [
    (None, None),
    ("surprise", "surprise 0.5, expected 1.0"),
    ("source", "/rows/public.entries/rows"),
    ("tags", "/rows/public.entries/rows"),
    ("duplicate", "/rows/public.entries/rows"),
])
def test_clean_exit_store_is_held_to_its_whole_expected_row(harness, change, expected):
    from embedding_fixture import mean_unit_vector
    import w2e_clean_state as clean

    text = "The counters note about the build cache."
    before = _bank()
    changes = {"source": "pseudolife-mcp", "tags": ["counter-cache"]}
    if change == "surprise":
        changes["surprise"] = 0.5
    elif change == "source":
        changes["source"] = "agent"
    elif change == "tags":
        changes["tags"] = []
    after = _stored(before, 1, text, **changes)
    if change == "duplicate":
        after = _stored(after, 2, text, source="pseudolife-mcp", tags=["counter-cache"])
    differences = clean.store_diffs(before, after, text=text, source="pseudolife-mcp",
                                    tags=["counter-cache"], window=(9.0, 11.0), surprise=1.0,
                                    vector=mean_unit_vector(text))
    if expected is None:
        assert differences == []
    else:
        assert any(expected in difference for difference in differences), differences


@pytest.mark.parametrize("name, text", [("vector_1", "The backup job runs at 02:00 nightly."),
                                        ("vector_2", "The cache TTL is 300 seconds.")])
def test_fixture_vectors_equal_the_captured_seed_vectors(name, text):
    # The seed rows were captured from the frozen Python daemon running the
    # graph itself (commit_loss_seed_rows.md), independently of this oracle.
    from embedding_fixture import mean_unit_vector

    captured = json.loads((Path(__file__).with_name("commit_loss_seed_rows.json"))
                          .read_text(encoding="utf-8"))["vectors"][name]
    assert all(abs(a - b) <= 1e-6 for a, b in zip(json.loads(captured), mean_unit_vector(text)))
    assert len(json.loads(captured)) == 1024


def test_fixture_surprises_count_a_text_stored_twice(harness):
    once = harness.fixture_surprises(["The counters note about the build cache."])
    assert once == [1.0]
    # The second copy is an exact duplicate: 0, not dropped.
    assert harness.fixture_surprises(["The counters note about the build cache."] * 2) == [1.0, 0.0]


def _clean_run(harness, monkeypatch, tmp_path, dumps, *, fixture=False, ops=None):
    """run_clean_lifecycle with every bank dump given, defaulting to two stores."""
    import background_sessions
    import psycopg
    import w2e_shutdown_seed

    texts = ["The counters note about the build cache.",
             "The counters note about the token rotation."]
    scenario = {"seed": [], "config": None, "env": {},
                "ops": ops or [harness.store(text, source="pseudolife-mcp") for text in texts]}
    states = iter(dumps)
    monkeypatch.setattr(harness.time, "time", lambda: 10.0)
    monkeypatch.setattr(harness.pg, "name", lambda label: label)
    monkeypatch.setattr(harness.pg, "create", lambda name, template=None: f"postgresql://x/{name}")
    monkeypatch.setattr(harness.pg, "base_database", lambda: None)
    monkeypatch.setattr(w2e_shutdown_seed, "prepare_empty", lambda dsn, name, copied: None)
    monkeypatch.setattr(harness.daemons, "make_home", lambda root, label, config: tmp_path)
    monkeypatch.setattr(harness.daemons, "free_port", lambda: 1)
    monkeypatch.setattr(harness.daemons, "base_env", lambda home, env: env)
    monkeypatch.setattr(harness.daemons, "rust_daemon", lambda *a: SimpleNamespace(
        start=lambda timeout: None, stop=lambda: None, port=1))
    monkeypatch.setattr(harness.w1a, "wait_settled", lambda ports, token: None)
    monkeypatch.setattr(harness, "warmup_expected", lambda scn: False)
    monkeypatch.setattr(harness, "offline_fixture_model", lambda env: fixture)
    monkeypatch.setattr(harness, "Mcp", lambda port: SimpleNamespace(init=lambda: None))
    monkeypatch.setattr(harness, "run_op", lambda op, port, client, dsn: {
        "isError": False, "value": {"stored": True}})
    monkeypatch.setattr(harness.dbstate, "dump", lambda dsn: next(states))
    monkeypatch.setattr(background_sessions, "graceful_stop", lambda daemon: None)
    entry = iter([(1, 1.0), (2, 0.0085828)])

    class Connection:
        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

        def execute(self, query, params=()):
            return SimpleNamespace(fetchone=lambda: next(entry))

    monkeypatch.setattr(psycopg, "connect", lambda dsn, autocommit: Connection())
    result = harness.run_clean_lifecycle("probe", scenario, "probe", tmp_path / "daemon",
                                         tmp_path, [], None)
    return texts, {step["step"]: step["diffs"] for step in result["steps"]}, result


@pytest.mark.parametrize("extra_write", [False, True])
def test_late_projection_settles_before_the_next_search(harness, monkeypatch, tmp_path, extra_write):
    empty = _bank()
    pending = _searched(empty, 3, "repeat", [], {}, created_at=10.0)
    params = {"mcp_serve": {"version": 1, "top_k": 1, "elapsed_ms": 1.0, "entries": []}}
    settled = _searched(empty, 3, "repeat", [], params, created_at=10.0)
    if extra_write:
        settled = _stored(settled, 1, "unrelated write")
    second = _searched(settled, 4, "repeat", [], params, created_at=10.0)
    op = harness.tool("memory_search", query="repeat", top_k=1)
    _, diffs, _ = _clean_run(harness, monkeypatch, tmp_path,
                             [empty, empty, empty, pending, settled, settled, second], ops=[op, op])
    assert bool(diffs[1]) is extra_write
    assert diffs[2] == []


@pytest.mark.parametrize("between", [False, True])
def test_a_write_between_clean_exit_steps_differs(harness, monkeypatch, tmp_path, between):
    empty = _bank()
    first = _stored(empty, 1, "The counters note about the build cache.", source="pseudolife-mcp")
    # Between the first store's last dump and the second store's first one, a
    # row lands that no step wrote: a late write absorbed into the baseline.
    start = (_stored(first, 9, "a write after the first answer", source="agent")
             if between else first)
    second = _stored(start, 2, "The counters note about the token rotation.",
                     source="pseudolife-mcp", surprise=0.0085828)
    texts, diffs, _ = _clean_run(harness, monkeypatch, tmp_path,
                                 [empty, empty, empty, first, start, second])
    assert not any("between steps" in d for d in diffs[1])
    assert any("between steps" in d for d in diffs[2]) is between


@pytest.mark.parametrize("surprise, differs", [(1.0, False), (0.5, True)])
def test_the_first_clean_exit_store_is_pinned_under_any_model(harness, monkeypatch, tmp_path,
                                                             surprise, differs):
    empty = _bank()
    first = _stored(empty, 1, "The counters note about the build cache.",
                    source="pseudolife-mcp", surprise=surprise)
    second = _stored(first, 2, "The counters note about the token rotation.",
                     source="pseudolife-mcp", surprise=0.0085828)
    _, diffs, result = _clean_run(harness, monkeypatch, tmp_path,
                                  [empty, empty, empty, first, first, second])
    assert result["pins"] == {"fixture_values": False, "fixture_vectors": False,
                              "first_surprise": True}
    assert any("expected 1.0" in d for d in diffs[1]) is differs
    # The second store has neighbours under an unknown model: range only.
    assert not any("expected" in d for d in diffs[2])


@pytest.mark.parametrize("scenario", ["counters-restore", "search-after-restart"])
def test_clean_exit_uses_native_lifecycle_runner(harness, monkeypatch, tmp_path, scenario):
    def reject_oracle(*args, **kwargs):
        pytest.fail("clean-exit scenario prepared a Python template")

    def native(name, config, tag, binary, root, owned, mutant):
        assert name == scenario
        assert config is harness.SCENARIOS[scenario]
        assert tag == scenario.replace("-", "_")
        assert root == tmp_path
        return {"scenario": name, "steps": [], "stats": {}}

    monkeypatch.setattr(harness, "prepare_template", reject_oracle)
    monkeypatch.setattr(harness, "run_clean_lifecycle", native, raising=False)
    result = harness.run_scenario(scenario, tmp_path / "candidate", tmp_path, "live", False, {})
    assert result["scenario"] == scenario


@pytest.mark.parametrize("change", [None, "history", "interactions", "preset", "unsaved"])
def test_saved_counter_history_rejects_a_same_length_rewrite(harness, change):
    value = {"preset_name": "flat", "interaction_count": 2, "updated_at": 5.0,
             "surprise_history": {"flat": [0.75, 0.25]}}
    if change == "history":
        value["surprise_history"]["flat"] = [0.0, 0.0]
    elif change == "interactions":
        value["interaction_count"] = 3
    elif change == "preset":
        value["preset_name"] = "standard"
    elif change == "unsaved":
        value["updated_at"] = None
    assert harness.saved_counter_history_matches(value, [0.75, 0.25]) is (change is None)


@pytest.mark.parametrize("row", [None, ("flat", 2, 0, 1, {"flat": 1}, {"flat": [1.0]}, [], 5.0)])
def test_read_counters_names_each_column_of_the_singleton_row(harness, monkeypatch, row):
    import psycopg

    seen = []

    class Connection:
        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

        def execute(self, query):
            seen.append(query)
            return SimpleNamespace(fetchone=lambda: row)

    monkeypatch.setattr(psycopg, "connect", lambda dsn, autocommit: Connection())
    value = harness.read_counters("postgresql://fixture/pl_cf_w2e_counters")
    assert seen == ["SELECT " + ", ".join(harness.COUNTERS_COLUMNS) + " FROM cms_counters WHERE id = 1"]
    if row is None:
        assert value is None
    else:
        assert value == dict(zip(harness.COUNTERS_COLUMNS, row))
        assert value["interaction_count"] == 2 and value["preset_name"] == "flat"


def test_commit_loss_refuses_a_copied_base_bank_before_creating_one(harness, monkeypatch):
    commit_loss = importlib.import_module("commit_loss")
    monkeypatch.setattr(commit_loss.pgdisposable, "base_database", lambda: "pl_cf_mir_base")
    monkeypatch.setattr(commit_loss.pg, "create", lambda *a, **k: pytest.fail("created a bank"))
    owned = []
    with pytest.raises(RuntimeError, match="unset PL_HARNESS_BASE_DATABASE"):
        commit_loss.prepare_template("supersede", owned)
    assert owned == []


@pytest.mark.parametrize("copied", [False, True])
def test_shutdown_seed_replays_rows_only_into_a_fresh_bank(harness, monkeypatch, copied):
    import psycopg
    import w2e_shutdown_seed as seed

    monkeypatch.delenv("PL_HARNESS_BASE_DATABASE", raising=False)
    calls = []

    class Connection:
        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

    monkeypatch.setattr(seed, "replay", lambda dsn, name: calls.append(("replay", dsn, name)))
    monkeypatch.setattr(seed, "require_fixture_database", lambda name: calls.append(("fixture", name)))
    monkeypatch.setattr(seed, "initialize_bank", lambda conn: calls.append(("initialize",)))
    monkeypatch.setattr(psycopg, "connect", lambda dsn: Connection())
    dsn = "postgresql://fixture@127.0.0.1:5434/pl_cf_w2e_copy_t"
    seed.prepare_empty(dsn, "counters-restore", copied=copied)
    if copied:
        # A copied real bank keeps its rows; only the shared initializer runs.
        assert calls == [("fixture", "pl_cf_w2e_copy_t"), ("initialize",)]
    else:
        assert calls == [("replay", dsn, "counters-restore")]


@pytest.mark.parametrize("mutant, verdict", [
    ({"exit": 0, "tracked_drain": False, "persisted": 0}, "caught"),
    ({"exit": 0, "tracked_drain": True, "persisted": 0}, "MISSED"),
    ({"exit": 0, "tracked_drain": False, "persisted": 1}, "MISSED"),
    ({"exit": 1, "tracked_drain": False, "persisted": 0}, "MISSED"),
    ({"exit": 0, "tracked_drain": False, "persisted": 0, "no_loss_difference": True}, "MISSED"),
])
def test_shutdown_mutant_is_caught_only_when_it_loses_the_untracked_store(
        harness, monkeypatch, tmp_path, capsys, mutant, verdict):
    module = importlib.import_module("w2e_shutdown")
    monkeypatch.setattr(sys, "argv", ["w2e_shutdown.py", "--rust-bin", "candidate", "--out",
                                      str(tmp_path / "result.json"), "--mutant", "store-cancellable"])
    monkeypatch.setattr(harness.daemons, "scratch_root", lambda: tmp_path)
    monkeypatch.setattr(module, "prepare_template", lambda owned: "template")
    healthy = {"exit": 0, "tracked_drain": True, "persisted": 1}
    lost = [] if mutant.pop("no_loss_difference", False) else [module.LOST_STORE]

    def arm(binary, root, template, label, mutant_name, owned):
        if label == "rust":
            return dict(healthy), []
        return dict(mutant), [*lost, "mutant: blocked store did not appear in the admitted-write drain"]

    monkeypatch.setattr(module, "run_arm", arm)
    assert module.main() == (verdict != "caught")
    assert f"mutant store-cancellable: {verdict}" in capsys.readouterr().out


@pytest.mark.parametrize("field", ["entry_id", "score", "components"])
def test_restart_served_witness_rejects_wrong_retrieval_log(harness, field):
    entries = [{"id": 1, "score": 0.8, "via": None, "bank": None}]
    logged = [{"entry_id": 1, "score": 0.8, "rank": 0, "via": None, "bank": None,
               "components": {"dense": 0.8}}]
    prior = {1: {"dense": 0.8}}
    assert not harness.restart_served_diffs(entries, logged, prior)
    logged[0][field] = {"entry_id": 2, "score": 0.0, "components": {"dense": 0.0}}[field]
    assert harness.restart_served_diffs(entries, logged, prior)


def test_recording_keeps_other_scenarios_after_clean_exit_rows(harness, monkeypatch, tmp_path):
    monkeypatch.setattr(harness, "SCENARIOS", {
        "store-defaults": {}, "counters-restore": {"clean_stop": True}, "health-consistency": {},
    })
    monkeypatch.setattr(harness, "run_root", lambda: tmp_path)
    monkeypatch.setattr(sys, "argv", ["w2e.py", "live", "--record", "--rust-bin", "candidate"])
    seen = []

    def scenario(name, binary, root, mode, record, tol, **kwargs):
        assert record
        seen.append(name)
        return {"scenario": name, "steps": [], "stats": {}}

    monkeypatch.setattr(harness, "run_scenario", scenario)
    assert harness.main() == 0
    assert seen == ["store-defaults", "health-consistency"]


def test_explicit_clean_exit_recording_refuses_before_any_writes(harness, monkeypatch, capsys):
    monkeypatch.setattr(harness, "run_root", lambda: pytest.fail("recording made a scratch root"))
    monkeypatch.setattr(sys, "argv", [
        "w2e.py", "live", "--record", "--rust-bin", "candidate", "--only", "store-defaults", "counters-restore",
    ])
    with pytest.raises(SystemExit, match="2"):
        harness.main()
    assert "omit --record for counters-restore" in capsys.readouterr().err


@pytest.mark.parametrize("mode,stage", [
    ("live", "template-create"), ("live", "seed-start"),
    ("live", "clone-create"), ("live", "arm-start"),
    ("golden", "snapshot"), ("golden", "arm-start"),
])
def test_failure_cleans_only_this_scenarios_databases(harness, monkeypatch, tmp_path, mode, stage):
    h = harness
    prior = h.pg.name("pl_cf_w2e_prior")
    present, dropped, daemons = {prior}, [], []
    creates, starts = 0, 0
    monkeypatch.setitem(h.SCENARIOS, "cleanup", {"config": None, "seed": [], "ops": []})
    monkeypatch.setattr(h, "GOLDENS", tmp_path)
    (tmp_path / "cleanup.json").write_text(json.dumps({"steps": []}), encoding="utf-8")

    def create(name, **kwargs):
        nonlocal creates
        creates += 1
        present.add(name)
        if (stage == "template-create" and creates == 1
                or stage == "clone-create" and creates == 3):
            raise FixtureFailure(stage)
        return name

    def drop(name):
        h.pg.NAMES.require_owned(name)
        dropped.append(name)
        present.discard(name)

    def dump(dsn):
        if stage == "snapshot":
            raise FixtureFailure(stage)
        return {}

    class Daemon:
        port = 1
        started = stopped = False

        def __init__(self, *args, **kwargs):
            daemons.append(self)

        def start(self, timeout):
            self.launch()
            return self.wait(timeout)

        def launch(self):  # daemons.start_all launches every arm, then waits
            self.started = True
            return self

        def wait(self, timeout, stages=None):
            nonlocal starts
            starts += 1
            if (stage == "seed-start" or stage == "arm-start"
                    and starts == (2 if mode == "live" else 1)):
                raise FixtureFailure(stage)
            return self

        def stop(self):
            self.stopped = True

    monkeypatch.setattr(h.pg, "create", create)
    monkeypatch.setattr(h.pg, "drop", drop)
    monkeypatch.setattr(h.dbstate, "dump", dump)
    monkeypatch.setattr(h.daemons, "python_daemon", Daemon)
    monkeypatch.setattr(h.daemons, "rust_daemon", Daemon)
    monkeypatch.setattr(h.w1a, "wait_settled", lambda *args, **kwargs: None)
    monkeypatch.setattr(h, "Mcp", lambda port: SimpleNamespace(init=lambda: None))
    with pytest.raises(FixtureFailure, match=stage):
        h.run_scenario("cleanup", tmp_path / "candidate", tmp_path, mode, False, {})
    assert present == {prior}
    assert prior not in dropped
    assert all(d.stopped for d in daemons if d.started)


def test_fact_embeddings_are_compared_by_fact_id(harness):
    def state(embedding):
        return {"rows": {"public.facts": {
            "columns": ["id", "embedding", "asserted_at"],
            "rows": [[7, embedding, 1.0]],
        }}}

    python, rust = state("[1.0,0.0]"), state("[0.0,1.0]")
    a, b = harness.extract_fact_numeric(python), harness.extract_fact_numeric(rust)
    assert python == rust and a == {7: [1.0, 0.0]}
    tolerance = json.loads(harness.TOLERANCE_FILE.read_text(encoding="utf-8"))
    differences = harness.compare_numeric({"facts": a}, {"facts": b}, tolerance, {})
    assert len(differences) == 1 and differences[0].startswith("facts[7].embedding")
    assert harness.compare_numeric({"facts": a}, {"facts": dict(a)}, tolerance, {}) == []


def test_fact_clocks_and_the_supersession_log_keep_only_presence(harness, monkeypatch):
    monkeypatch.setattr(harness.w1a, "scrub_declared_rows", lambda state, before: {"state": state})
    state = {"rows": {
        "public.facts": {"columns": ["id", "tx_time", "hlc_phys", "hlc_logical", "superseded_at"],
                         "rows": [[1, 5.5, 1700000000000, 0, None]]},
        "public.meta": {"columns": ["key", "value"], "rows": [
            ["cortex_supersession_log", [{"timestamp": 9.5, "reason": "newer_wins"}]]]},
    }}
    normalized, _, _ = harness.normalize_state(state, {"rows": {}})
    assert normalized["rows"]["public.facts"]["rows"] == [[1, "<clock>", "<clock>", 0, None]]
    assert normalized["rows"]["public.meta"]["rows"] == [
        ["cortex_supersession_log", [{"timestamp": "<clock>", "reason": "newer_wins"}]]]


def test_fact_answers_compare_clocks_by_presence_and_age_by_one_step(harness):
    def answer(t, age, current_age):
        return {"isError": False, "value": {
            "action": "contested", "asserted_at": t, "superseded_at": None, "age": age,
            "current": {"tx_time": t, "age": current_age}}}

    assert harness.compare_response(answer(1.0, "just now", "1 minute ago"),
                                    answer(2.0, "just now", "just now"), {}, {}) == []
    assert harness.compare_response(answer(1.0, "just now", "59 minutes ago"),
                                    answer(2.0, "just now", "1 hour ago"), {}, {}) == []
    # Two steps apart, or a clock present on one side only, still differ.
    assert harness.compare_response(answer(1.0, "just now", "2 minutes ago"),
                                    answer(2.0, "just now", "just now"), {}, {})
    assert harness.compare_response(answer(1.0, "just now", "just now"),
                                    answer(None, "just now", "just now"), {}, {})


# A record's age on a real bank's copy, where the arms run minutes apart
# (dream-rollback, dream-rollback-persistence; forced run).

def fact_answer(age, asserted_at):
    return {"isError": False, "value": {"contenders": [], "record": {
        "age": age, "asserted_at": asserted_at, "attribute": "region", "entity": "Deploy Target",
        "kind": "scalar", "value": "staging"}}}


def clocks(anchor, start, end, asserted_at, since=900.0):
    return {"window": (start, end), "anchors": {("staging", asserted_at): anchor}, "since": since}


def test_age_compares_against_each_arms_own_clock(harness):
    """Python's arm wrote at 1000 and read at 1250 ("4 minutes ago"); Rust's
    wrote at 1100 and read at 1260 ("2 minutes ago"). Each age is the
    formatter's for its own record and window, so they compare equal."""
    py, rs = fact_answer("4 minutes ago", 990.0), fact_answer("2 minutes ago", 1090.0)
    ages = {"python": clocks(1000.0, 1249.0, 1251.0, 990.0),
            "rust": clocks(1100.0, 1259.0, 1261.0, 1090.0)}
    assert harness.compare_response(py, rs, {}, {}, ages=ages) == []
    # Without the arms' clocks, two steps apart still differ.
    assert harness.compare_response(py, rs, {}, {})


@pytest.mark.parametrize("rust_age", [
    "2 minute ago",     # malformed: the unit's plural is the formatter's
    "120 seconds ago",  # a unit the formatter never writes
    "0 minutes ago",    # "just now" below one minute
    "60 minutes ago",   # "1 hour ago" from one hour
    "3 days ago",       # well-formed, but older than its own record
    "just now",         # well-formed, but younger than its own record
])
def test_a_malformed_or_implausible_age_still_differs(harness, rust_age):
    py, rs = fact_answer("4 minutes ago", 990.0), fact_answer(rust_age, 1090.0)
    ages = {"python": clocks(1000.0, 1249.0, 1251.0, 990.0),
            "rust": clocks(1100.0, 1259.0, 1261.0, 1090.0)}
    assert harness.compare_response(py, rs, {}, {}, ages=ages)


def test_an_age_from_the_wrong_anchor_still_differs(harness):
    """An age computed from ``asserted_at`` where the formatter uses the
    record's ``tx_time`` (here 1100) is well-formed but not this record's."""
    py, rs = fact_answer("4 minutes ago", 990.0), fact_answer("2 minutes ago", 990.0)
    ages = {"python": clocks(1000.0, 1249.0, 1251.0, 990.0),
            "rust": clocks(1100.0, 1259.0, 1261.0, 990.0)}
    ages["rust"]["anchors"] = {("staging", 990.0): 1220.0}
    assert harness.compare_response(py, rs, {}, {}, ages=ages)


def test_set_members_and_removed_rows_compare_by_their_own_anchors(harness):
    def member(age, at):
        return {"age": age, "asserted_at": at, "kind": "member", "value": "signed tag"}

    py = {"isError": False, "value": {"record": {"kind": "set", "members": [],
                                                 "removed": [member("4 minutes ago", 990.0)]}}}
    rs = {"isError": False, "value": {"record": {"kind": "set", "members": [],
                                                 "removed": [member("2 minutes ago", 1090.0)]}}}
    ages = {"python": {"window": (1249.0, 1251.0), "anchors": {("signed tag", 990.0): 1000.0}, "since": 900.0},
            "rust": {"window": (1259.0, 1261.0), "anchors": {("signed tag", 1090.0): 1100.0}, "since": 900.0}}
    assert harness.compare_response(py, rs, {}, {}, ages=ages) == []


def test_a_side_whose_record_clock_did_not_move_still_differs(harness):
    """Review (Opus): each age checked only against its own side's row, so a
    side that failed to move tx_time (a re-confirmation) read "2 hours ago"
    against "just now" and both fitted. The anchors must agree: the same
    copied base row, or both written during this run."""
    py, rs = fact_answer("just now", 990.0), fact_answer("2 hours ago", 990.0)
    ages = {"python": clocks(1240.0, 1249.0, 1251.0, 990.0, since=1200.0),
            "rust": clocks(-6000.0, 1259.0, 1261.0, 990.0, since=1200.0)}
    assert harness.compare_response(py, rs, {}, {}, ages=ages)
    # The near miss: the same copied base row (one anchor, older than the
    # run) read more than one step apart by slow arms still compares equal
    # (the one-step rule alone would not).
    base = {"python": clocks(0.0, 3539.0, 3541.0, 990.0, since=3500.0),
            "rust": clocks(0.0, 7210.0, 7212.0, 990.0, since=3500.0)}
    assert harness.compare_response(fact_answer("59 minutes ago", 990.0), fact_answer("2 hours ago", 990.0),
                                    {}, {}, ages=base) == []


def test_age_anchors_read_each_facts_row_tx_time_or_asserted_at(harness):
    raw = {"rows": {"public.facts": {
        "columns": ["id", "value", "asserted_at", "tx_time"],
        "rows": [[1, "staging", 990.0, 1000.0], [2, "eu-west", 995.0, None],
                 # two rows the key cannot tell apart: no anchor
                 [3, "dup", 5.0, 6.0], [4, "dup", 5.0, 7.0]]}}}
    anchors = harness.age_anchors(raw)
    assert anchors[("staging", 990.0)] == 1000.0
    assert anchors[("eu-west", 995.0)] == 995.0
    assert ("dup", 5.0) not in anchors
    assert harness.age_anchors({"rows": {}}) == {}


def test_the_console_harness_passes_the_arms_clocks_through(harness):
    """w2d_console installs its own compare_response on w2e: the run loop's
    clocks reach w2e's through it."""
    import w2d_console
    py, rs = fact_answer("4 minutes ago", 990.0), fact_answer("2 minutes ago", 1090.0)
    ages = {"python": clocks(1000.0, 1249.0, 1251.0, 990.0),
            "rust": clocks(1100.0, 1259.0, 1261.0, 1090.0)}
    assert w2d_console.compare_response(py, rs, {}, {}, ages) == []
    assert w2d_console.compare_response(py, rs, {}, {})

def test_fact_set_scenarios_reach_every_declared_mutant(harness):
    names = [n for n in harness.SCENARIOS if n.startswith("fact-set-")]
    assert names, "no fact_set scenarios"
    fact_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-fact-set-")]
    assert len(fact_mutants) == 4
    ops = [op for n in names for op in harness.SCENARIOS[n]["ops"]]
    assert all(op["name"] == "memory_fact_set" for op in ops)
    # SQL is seed-only: the compared operations all go through MCP, except a
    # declared external write (another process) in a declared scenario.
    assert all(op["op"] != "sql" or (op.get("external") and n in harness.EXTERNAL_WRITES)
               for n in harness.SCENARIOS for op in harness.SCENARIOS[n]["ops"])


def test_set_scenarios_reach_every_declared_mutant(harness):
    names = [n for n in harness.SCENARIOS if n.startswith("set-")]
    assert set(names) == {"set-add-branches", "set-add-aggregate", "set-cap"}
    set_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-set-")]
    assert set_mutants == ["mcp-set-add-no-convert", "mcp-set-remove-noop"]
    ops = [op for n in names for op in harness.SCENARIOS[n]["ops"]]
    assert {op["name"] for op in ops} == {"memory_set_add", "memory_set_remove"}
    assert all(set(op["args"]) == {"entity", "attribute", "member"} for op in ops)
    # The cap's hundred members are one seed statement, never compared ops.
    cap_seed = harness.SCENARIOS["set-cap"]["seed"]
    assert [op["op"] for op in cap_seed] == ["sql"]
    assert "generate_series(0, 99)" in cap_seed[0]["sql"]


def test_fact_resolve_scenarios_reach_every_declared_mutant(harness):
    names = [n for n in harness.SCENARIOS if n.startswith("fact-resolve-")]
    assert set(names) == {"fact-resolve-scalar", "fact-resolve-set-slot"}
    resolve_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-fact-resolve-")]
    assert resolve_mutants == ["mcp-fact-resolve-no-user-tier", "mcp-fact-resolve-reject-noop",
                               "mcp-fact-resolve-no-set-guard"]
    ops = [op for n in names for op in harness.SCENARIOS[n]["ops"]]
    resolves = [op for op in ops if op["name"] == "memory_fact_resolve"]
    assert all(set(op["args"]) == {"entity", "attribute", "accept"} for op in resolves)
    # Both answers are exercised at a set slot and at a scalar slot.
    accepts = {(n, op["args"]["accept"]) for n in names for op in harness.SCENARIOS[n]["ops"]
               if op["name"] == "memory_fact_resolve"}
    assert {("fact-resolve-scalar", True), ("fact-resolve-scalar", False),
            ("fact-resolve-set-slot", True), ("fact-resolve-set-slot", False)} <= accepts
    # Contenders are parked through the tools, never by SQL.
    assert all(op["op"] == "tool" for n in names for op in harness.SCENARIOS[n]["seed"])


def test_after_stop_sql_runs_once_the_seeding_daemon_has_stopped(harness, monkeypatch, tmp_path):
    events = []

    class Daemon:
        port = 1

        def start(self, timeout):
            events.append("start")

        def stop(self):
            events.append("stop")

    class Client:
        def __init__(self, port):
            pass

        def init(self):
            pass

    def run_op(op, port, mcp, dsn):
        events.append(op.get("sql") or op["name"])
        return {"isError": False, "value": None}

    monkeypatch.setattr(harness.pg, "create", lambda name, **kw: "dsn")
    monkeypatch.setattr(harness.daemons, "python_daemon", lambda *a, **kw: Daemon())
    monkeypatch.setattr(harness.w1a, "wait_settled", lambda *a, **kw: None)
    monkeypatch.setattr(harness, "Mcp", Client)
    monkeypatch.setattr(harness, "run_op", run_op)
    scn = {"config": None, "seed": [harness.sql("late", after_stop=True),
                                    harness.sql("early"),
                                    harness.set_add("box", "tags", "a")]}
    harness.prepare_template(scn, "after_stop", tmp_path, [])
    assert events == ["start", "early", "memory_set_add", "stop", "late"]
    assert harness.SCENARIOS["set-cap"]["seed"][0]["after_stop"] is True


def test_dream_run_scenarios_switch_off_unported_stages_and_answer_every_request(harness):
    names = [n for n in harness.SCENARIOS if n.startswith("dream-run")]
    assert set(names) == {"dream-run", "dream-run-hold", "dream-run-empty", "dream-run-gates",
                          "dream-run-fallback", "dream-run-hints", "dream-run-literal",
                          "dream-run-outage", "dream-run-redirect", "dream-run-surrogate"}
    for n in names:
        scn = harness.SCENARIOS[n]
        config = scn["config"]
        # Lessons and the graph insight have their own scenarios.
        for switch in ("lessons:\n    enabled: false", "graph_insight:\n    enabled: false",
                       "stall_notice: false"):
            assert switch in config, (n, switch)
        # Only the fallback scenario configures a fallback endpoint (and so
        # probes the primary on every run).
        assert ("extractor_fallback" in scn) == (n == "dream-run-fallback")
        for reply in scn["extractor"]["replies"]:
            assert "sha256" not in reply, "vocab hints depend on embeddings: key by kind/user"
            assert reply["kind"] in ("claims", "events", "relations")
    run_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-dream-run-")]
    assert len(run_mutants) == 7
    src = Path(__file__).resolve().parents[1] / "src" / "dream"
    text = (src / "run.rs").read_text(encoding="utf-8") + (src / "relations.rs").read_text(
        encoding="utf-8")
    assert all(f'"{m}"' in text for m in run_mutants)
    extractor_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-dream-extractor-")]
    assert len(extractor_mutants) == 4
    text = (src / "extractor.rs").read_text(encoding="utf-8")
    assert all(f'"{m}"' in text for m in extractor_mutants)


def test_junk_judge_scenarios_switch_on_only_the_junk_judge(harness):
    import w2e_queue_judges as qj
    names = sorted(n for n in harness.SCENARIOS if n.startswith("junk-"))
    assert names == ["junk-auto", "junk-auto-reopen", "junk-shadow"]
    for n in names:
        scn = harness.SCENARIOS[n]
        config = scn["config"]
        assert 'junk_judge_mode: "off"' not in config, n
        for other in ("link_judge_mode", "curation_judge_mode", "candidate_judge_mode",
                      "judge_mode"):
            assert f'    {other}: "off"' in config, (n, other)
        assert scn["shared_stub"] is True
        for reply in scn["extractor"]["replies"]:
            assert reply["kind"] == "judge_junk" and "verdicts" in reply
    assert set(qj.MUTANTS) <= set(harness.MUTANTS)
    dream = Path(__file__).resolve().parents[1] / "src" / "dream"
    src = "".join((dream / f).read_text(encoding="utf-8")
                  for f in ("queue_judges.rs", "candidates.rs", "curation_judge.rs"))
    assert all(f'"{m}"' in src for m in qj.MUTANTS)


def test_link_judge_scenarios_switch_on_only_the_link_judge(harness):
    import w2e_queue_judges as qj
    names = sorted(n for n in harness.SCENARIOS if n.startswith("link-"))
    assert names == ["link-auto", "link-auto-reopen", "link-shadow", "link-two-vote",
                     "link-two-vote-same-model"]
    for n in names:
        scn = harness.SCENARIOS[n]
        config = scn["config"]
        assert 'link_judge_mode: "off"' not in config, n
        assert "link_judge_two_vote: " in config, n
        for other in ("junk_judge_mode", "curation_judge_mode", "candidate_judge_mode",
                      "judge_mode"):
            assert f'    {other}: "off"' in config, (n, other)
        assert scn["shared_stub"] is True and n in harness.EXTERNAL_WRITES
        for reply in scn["extractor"]["replies"]:
            assert reply["kind"] == "judge_links" and "verdicts" in reply
        # No proposal is seeded where a judge could race the first comparison.
        assert all("edge_proposals" not in op.get("sql", "") for op in scn["seed"])
    assert {"mcp-dream-link-retype-applied", "mcp-dream-link-two-vote-same-model"} <= set(
        qj.MUTANTS)


def test_candidate_judge_scenarios_switch_on_only_the_candidate_judge(harness):
    import w2e_queue_judges as qj
    names = sorted(n for n in harness.SCENARIOS if n.startswith("candidate-"))
    assert names == ["candidate-auto", "candidate-auto-reopen", "candidate-shadow"]
    for n in names:
        scn = harness.SCENARIOS[n]
        config = scn["config"]
        assert 'candidate_judge_mode: "off"' not in config, n
        for other in ("junk_judge_mode", "curation_judge_mode", "link_judge_mode",
                      "judge_mode"):
            assert f'    {other}: "off"' in config, (n, other)
        assert scn["shared_stub"] is True and n in harness.EXTERNAL_WRITES
        # Seeded with dreaming off: no judge runs before the first comparison.
        assert "enabled: false" in scn["seed_config"]
        for reply in scn["extractor"]["replies"]:
            assert reply["kind"] == "judge_candidates" and "verdicts" in reply
        # The first op is the apply whose watermark the judge waits for.
        assert scn["ops"][0]["args"]["apply"] is True
        assert scn["ops"][0]["settle"]["until"] == qj.CANDIDATES_DONE
    assert {"mcp-dream-candidate-dismiss-unrecorded",
            "mcp-dream-candidate-endpoint-stale"} <= set(qj.MUTANTS)


def test_curation_judge_scenarios_settle_before_their_first_comparison(harness):
    import w2e_queue_judges as qj
    names = sorted(n for n in harness.SCENARIOS if n.startswith("curation-"))
    assert names == ["curation-auto", "curation-auto-distinct",
                     "curation-auto-distinct-reopen", "curation-auto-fold", "curation-shadow"]
    for n in names:
        scn = harness.SCENARIOS[n]
        config = scn["config"]
        assert 'curation_judge_mode: "off"' not in config, n
        for other in ("junk_judge_mode", "candidate_judge_mode", "link_judge_mode",
                      "judge_mode"):
            assert f'    {other}: "off"' in config, (n, other)
        assert scn["shared_stub"] is True and n in harness.EXTERNAL_WRITES
        # The judge runs from the daemons' start: the first comparison waits.
        assert scn["init_settle"]["until"].startswith(qj.CURATION_JUDGED)
        assert "enabled: false" in scn["seed_config"]
        for reply in scn["extractor"]["replies"]:
            assert reply["kind"] == "judge_slot_pairs" and "verdicts" in reply
    assert ("curation_judgments", "judged_at") in harness.CLOCK
    assert "curation_judgments" in harness.JUDGE_TABLES
    assert {"mcp-dream-curation-distinct-unmarked",
            "mcp-dream-curation-shadow-dismisses",
            "mcp-dream-curation-fold-unaudited"} <= set(qj.MUTANTS)


def test_recording_without_only_keeps_nonqueue_rows(harness, monkeypatch, tmp_path):
    selected = {"store-defaults": {}, "link-auto": {}, "counters-restore": {}}
    monkeypatch.setattr(harness, "SCENARIOS", selected)
    monkeypatch.setattr(harness, "run_root", lambda: tmp_path)
    monkeypatch.setattr(sys, "argv", ["w2e.py", "live", "--record", "--rust-bin", "candidate"])
    seen = []

    def scenario(name, binary, root, mode, record, tol, **kwargs):
        assert record
        seen.append(name)
        return {"scenario": name, "steps": [], "stats": {}}

    monkeypatch.setattr(harness, "run_scenario", scenario)
    assert harness.main() == 0
    assert seen == ["store-defaults", "counters-restore"]


def test_explicit_queue_recording_refuses_before_any_writes(harness, monkeypatch, capsys):
    monkeypatch.setattr(harness, "run_root", lambda: pytest.fail("recording made a scratch root"))
    monkeypatch.setattr(sys, "argv", [
        "w2e.py", "live", "--record", "--rust-bin", "candidate", "--only", "store-defaults", "link-auto",
    ])
    with pytest.raises(SystemExit, match="2"):
        harness.main()
    assert "omit --record for link-auto" in capsys.readouterr().err


def queue_fixture_observation(harness, monkeypatch, name):
    from w2e_queue_contract import (
        expected_hashes, load_contract, pinned_bank, resolve_hashes, step_diffs, unpack_vectors,
    )

    contract = load_contract()
    reference = contract["scenarios"][name][-1]
    origin = "http://127.0.0.1:1"
    hashes = expected_hashes(contract, origin)
    state = pinned_bank(contract, reference, {}, hashes)
    answer = resolve_hashes(reference["answer"], hashes)
    numeric = unpack_vectors(contract["numeric"][reference["numeric"]], contract["vectors"])
    monkeypatch.setattr(harness, "normalize_state", lambda *a: (state, numeric, {}))
    monkeypatch.setattr(harness, "ts_tokens", lambda *a: {})

    def check():
        return step_diffs(harness, contract, reference, {"op": "tool"}, answer, state,
                          {"catalog": state["catalog"]}, [], origin, {}, hashes)

    assert check() == []
    return state, answer, check


@pytest.mark.parametrize("name,table", [
    ("link-auto", "public.dismissed_pairs"),
    ("candidate-auto", "public.edge_proposals"),
    ("candidate-auto", "public.meta"),
    ("junk-auto", "public.dismissed_pairs"),
])
def test_queue_contract_rejects_an_extra_durable_row(harness, monkeypatch, name, table):
    state, _, check = queue_fixture_observation(harness, monkeypatch, name)
    rows = state["rows"][table]["rows"]
    extra = copy.deepcopy(rows[0])
    extra[0] = 9999 if isinstance(extra[0], int) else "unexpected fixture row"
    rows.append(extra)
    assert any(table in diff for diff in check())


def test_queue_contract_rejects_a_self_consistent_empty_review(harness, monkeypatch):
    _, answer, check = queue_fixture_observation(harness, monkeypatch, "link-auto")
    answer["value"].update(findings=[], counts={"total": 0})
    assert any("queue answer" in diff and "findings" in diff for diff in check())


def test_queue_contract_rejects_a_plausible_but_wrong_policy(harness, monkeypatch):
    state, _, check = queue_fixture_observation(harness, monkeypatch, "link-auto")
    identity = dict(state["rows"]["public.meta"]["rows"])["review_response_identity_v1_link"]
    identity["policy"] = "0" * 64
    assert any("review_response_identity_v1_link" in diff for diff in check())


def test_queue_request_contract_pins_every_verdict_key_and_tick(harness):
    from w2e_queue_contract import load_contract, request_diffs, verdict_keys

    pinned = load_contract()["scenarios"]
    assert pinned.keys() == harness._QUEUE_JUDGES.keys()
    for name, scenario in harness._QUEUE_JUDGES.items():
        assert len(pinned[name]) == len(scenario["ops"]) + 1
        asked = {(kind, endpoint, key) for step in pinned[name]
                 for _, _, _, kind, endpoint, keys in step["requests"] for key in keys}
        assert verdict_keys(scenario) == asked, name
    first, deferred = pinned["link-auto"][1]["requests"]
    assert deferred[5] == ["Beta Store|Hub"]
    assert request_diffs([first, deferred], [deferred, first])
    assert request_diffs([first, deferred], [first])
    requests = pinned["link-shadow"][1]["requests"]
    assert [row[4] for row in requests] == ["primary", "second"]


class _GateConn:
    """A psycopg connection double for ``write_between_ticks``: ``park()``
    answers the probe for the parked console read."""

    def __init__(self, log, park):
        self.log, self.park = log, park

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def execute(self, statement, params=None):
        self.log.append(("probe", params) if params else ("execute", statement))
        return SimpleNamespace(fetchone=lambda: (self.park(),))

    def commit(self):
        self.log.append(("commit", None))

    def rollback(self):
        self.log.append(("rollback", None))


class _GateClock:
    """The gate's clock: ``sleep`` advances it, so attempts, not wall time,
    decide when the deadline passes. The real thread join keeps the whole
    ``timeout_s`` for a console double that returns at once."""

    def __init__(self):
        self.now = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


def _gate_harness(log, called=None):
    def call(port, method, path, headers, body, timeout):
        log.append(("console", f"{method} {path}"))
        if called is not None:
            called.set()
        return {"status": 200}
    return SimpleNamespace(w1a=SimpleNamespace(call=call), AUTH=("Authorization", "Bearer t"))


def test_queue_external_write_commits_only_while_the_console_read_is_parked(harness, monkeypatch):
    import threading

    import w2e_queue_judges as q

    log, called = [], threading.Event()
    clock = _GateClock()
    monkeypatch.setattr(q, "time", SimpleNamespace(monotonic=clock.monotonic, sleep=clock.sleep))
    # The console read is parked only once the console call was made.
    monkeypatch.setattr(q.psycopg, "connect",
                        lambda dsn, autocommit=False: _GateConn(log, lambda: called.wait(60)))
    result = q.write_between_ticks(_gate_harness(log, called), 1, "dsn",
                                   "INSERT INTO edges VALUES (1)")
    assert result == {"isError": False, "value": None}
    steps = [entry for entry in log if entry[0] != "probe"]
    assert steps[:2] == [("execute", "SET lock_timeout = '30s'"),
                         ("execute", "LOCK TABLE entity_aliases IN ACCESS EXCLUSIVE MODE")]
    console = steps.index(("console", "GET /api/facts?limit=1"))
    write = steps.index(("execute", "INSERT INTO edges VALUES (1)"))
    assert console < write
    assert steps[-2:] == [("execute", "INSERT INTO edges VALUES (1)"), ("commit", None)]
    assert ("rollback", None) not in steps
    probes = [entry[1] for entry in log if entry[0] == "probe"]
    assert probes == [("entity_aliases", q.CONSOLE_ALIAS_READ)]


def test_queue_external_write_is_never_made_while_a_tick_holds_the_mutex(harness, monkeypatch):
    import w2e_queue_judges as q

    log = []
    clock = _GateClock()
    monkeypatch.setattr(q, "time", SimpleNamespace(monotonic=clock.monotonic, sleep=clock.sleep))
    monkeypatch.setattr(q.psycopg, "connect",
                        lambda dsn, autocommit=False: _GateConn(log, lambda: False))
    with pytest.raises(RuntimeError, match="was not made"):
        q.write_between_ticks(_gate_harness(log), 1, "dsn", "INSERT INTO edges VALUES (1)",
                              timeout_s=60.0, park_s=20.0)
    assert ("execute", "INSERT INTO edges VALUES (1)") not in log
    assert ("commit", None) not in log
    rollbacks = sum(entry == ("rollback", None) for entry in log)
    assert rollbacks >= 2
    assert rollbacks == sum(entry[0] == "console" for entry in log)
    assert clock.now >= 60.0


def test_queue_external_writes_are_all_sql_ops_the_gate_runs(harness):
    externals = [(name, op["sql"]) for name, scenario in harness._QUEUE_JUDGES.items()
                 for op in scenario["ops"] if op.get("external")]
    assert externals, "the queue scenarios move evidence out of band"
    assert all(op["op"] == "sql" for scenario in harness._QUEUE_JUDGES.values()
               for op in scenario["ops"] if op.get("external"))
    assert {name for name, _ in externals} >= {"candidate-auto-reopen", "link-auto-reopen",
                                               "junk-auto-reopen"}


def test_sweep_scenarios_settle_without_timing_on_their_mutants(harness):
    """Each sweep scenario's ``until`` must hold under its mutant too (a
    settle that times out crashes the mutants run instead of counting a
    diff), so what a mutant breaks is asserted by ``expect``."""
    import w2e_sweep as sw
    names = sorted(n for n in harness.SCENARIOS if n.startswith("sweep-"))
    assert names == ["sweep-analyzer-tick", "sweep-compaction", "sweep-deep-tick",
                     "sweep-dream-auto", "sweep-stall"]
    # Compaction runs on the sweep with dreams off, so the dream checks below
    # do not apply; its mutant must answer a diff, so no op settles on it.
    compaction = harness.SCENARIOS["sweep-compaction"]
    assert "  dream:\n    enabled: false\n" in compaction["config"]
    assert "  compaction:\n    enabled: true\n" in compaction["config"]
    assert not any(op.get("settle") for op in compaction["ops"])
    assert any(op.get("expect") for op in compaction["ops"])
    service = Path(__file__).resolve().parents[1] / "src" / "service.rs"
    assert '"compaction-off"' in service.read_text(encoding="utf-8")
    for n in (n for n in names if n != "sweep-compaction"):
        scn = harness.SCENARIOS[n]
        assert "  dream:\n    enabled: true\n" in scn["config"], n
        # The seeding daemon's sweep must not write what the arms compare.
        assert "  dream:\n    enabled: false\n" in scn["seed_config"], n
        settles = [scn.get("init_settle") or {}] + [op.get("settle") or {} for op in scn["ops"]]
        for settle in settles:
            until = settle.get("until") or ""
            for broken in ("deep_last_apply", "analyzer_duplicate_cursor",
                           "status = 'committed'"):
                assert broken not in until, (n, until)
    assert set(sw.MUTANTS) <= set(harness.MUTANTS)
    src = Path(__file__).resolve().parents[1] / "src" / "dream"
    text = "".join((src / f).read_text(encoding="utf-8") for f in ("ticks.rs", "deep.rs"))
    assert all(f'"{m}"' in text for m in sw.MUTANTS if m != "compaction-off")


def test_graph_insight_scenarios_register_their_clocks_and_mutants(harness):
    import w2e_graph_insight as gi
    names = sorted(n for n in harness.SCENARIOS if n.startswith("dream-insight-"))
    assert names == ["dream-insight-empty", "dream-insight-planted"]
    for n in names:
        # the insight is on (its default) until a restart switches it off
        assert "graph_insight:" not in harness.SCENARIOS[n]["config"]
    assert harness.CLOCK >= gi.CLOCK
    assert harness.META_CLOCK["graph_digest"] == {"computed_at"}
    assert set(gi.MUTANTS) <= set(harness.MUTANTS)
    src = (Path(__file__).resolve().parents[1] / "src" / "graph_insight.rs").read_text(
        encoding="utf-8")
    assert all(f'"{m}"' in src for m in gi.MUTANTS)


def test_graph_insight_scenarios_partition_independently_of_order(harness):
    """Bind each refresh to its captured shuffled and ordered observations."""
    from graph_insight_reference import refresh_references
    import w2e_graph_insight as gi

    for name, exact, real in refresh_references(gi.graphs()):
        assert exact == real, name


def test_dream_stage_scenarios_key_their_replies_and_register_their_mutants(harness):
    names = sorted(n for n in harness.SCENARIOS if n.startswith("dream-stages-"))
    assert names == ["dream-stages-digests", "dream-stages-infer", "dream-stages-inferred",
                     "dream-stages-lessons", "dream-stages-rules"]
    for n in names:
        scn = harness.SCENARIOS[n]
        # The graph insight has its own scenarios (dream-insight-*).
        assert "graph_insight:\n    enabled: false" in scn["config"], n
        for reply in scn["extractor"]["replies"]:
            assert "sha256" not in reply
            assert reply["kind"] in ("outcomes", "lessons", "rules", "digest"), (n, reply)
    stage_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-dream-stage-")]
    assert len(stage_mutants) == 7
    src = Path(__file__).resolve().parents[1] / "src"
    text = "".join((src / f).read_text(encoding="utf-8") for f in (
        "dream/stages.rs", "dream/lessons.rs", "dream/stage_calls.rs", "graph_review_slots.rs",
        "stores/lessons.rs"))
    assert all(f'"{m}"' in text for m in stage_mutants)


def test_dream_stage_stub_input_keeps_splits_and_signal_fields(harness):
    import hashlib

    # The native format and split also have direct tests in dream/stage_calls.rs.
    assert harness.split_context("ab\ncd", 1) == ["a", "b", "c", "d"]
    assert harness.split_context("xxxxxxxxx\ny", 4) == ["xxxx", "xxxx", "x\ny"]
    assert len(harness.DIGEST_B_PARTS) > 1
    assert "\n".join(harness.DIGEST_B_PARTS) == harness.DIGEST_B_CONTEXT
    assert all(len(part) <= harness.DIGEST_CHARS for part in harness.DIGEST_B_PARTS)
    signal = {"task": "write a note", "outcome": "success", "about": "a 'quoted' topic",
              "detail": "two\nlines", "polarity": "+", "origin": "inferred"}
    assert harness.fmt_signals([signal]) == (
        "[machine-inferred] [success] task='write a note' about=\"a 'quoted' topic\" "
        "detail='two\\nlines' polarity=+"
    )
    signals = (harness.RULE_SIGNALS, harness.LESSON_SIGNALS, [harness.INFERRED_SIGNAL],
               harness.LESSON_SIGNALS_3 + harness.LESSON_SIGNALS_4 + harness.LESSON_SIGNALS_5)
    # Frozen _format_signals at 88787b0e2, on the original four inputs.
    assert [hashlib.sha256(harness.fmt_signals(part).encode()).hexdigest() for part in signals] == [
        "d3a7134489dbadafdb6e7c278f6c4981d44e3f37f20dac21b575940e140146b2",
        "4c185d24fe9bdd522ff1baa3b43f6d2cd1a0228d9a016e997f5e507995935080",
        "a1862d216edf576e2e808781a0ddb4017302a8ea8ce95c0f272178468e630c38",
        "f2e37c63e284663f15369e3490dd4a3063a8b4060f787aac454818e392d85b98",
    ]


def test_lesson_write_clocks_and_episode_tokens_normalize(harness):
    import time
    now = time.time()
    assert harness._recent_clock(now) == "<clock>"
    assert harness._recent_clock(1700000000.0) == 1700000000.0
    assert harness._recent_clock_ms(now * 1000) == "<clock>"
    assert harness._recent_clock_ms(1700000000000) == 1700000000000
    emap = {"a" * 32: "<ep#0>"}
    assert harness._rename(["episode:" + "a" * 32, "episode:x"], emap) == [
        "episode:<ep#0>", "episode:x"]
    # Provenance sorted on raw ids is sorted again on the renamed tokens, so
    # two episodes order alike on both sides; an unsorted list keeps order.
    emap = {"f" * 32: "<ep#0>", "1" * 32: "<ep#1>"}
    raw = sorted(["episode:" + "f" * 32, "episode:" + "1" * 32, "signal:1"])
    assert harness._rename(raw, emap) == ["episode:<ep#0>", "episode:<ep#1>", "signal:1"]
    assert harness._rename(["signal:1", "episode:" + "f" * 32], emap) == [
        "signal:1", "episode:<ep#0>"]


def _lesson_state(signals, lesson, audit):
    return {"rows": {
        "public.outcome_signals": {"columns": ["id", "created_at"],
                                   "rows": [[i + 1, t] for i, t in enumerate(signals)]},
        "public.lessons": {"columns": ["id", "asserted_at", "last_confirmed", "tx_time",
                                       "valid_time"], "rows": [[1, *lesson]]},
        "public.store_decisions": {"columns": ["id", "record"],
                                   "rows": [[1, {"lesson": "x", "asserted_at": audit}]]},
    }}


def test_lesson_clocks_keep_their_equality_and_order(harness, monkeypatch):
    import time
    monkeypatch.setattr(harness.w1a, "scrub_declared_rows", lambda state, before: {"state": state})

    def norm(state):
        return harness.normalize_state(state, {"rows": {}})[0]["rows"]

    def side(t, valid=None, asserted=None, audit=None, confirmed=None):
        s1, s2, w = t, t + 1.5, t + 9.25
        return _lesson_state([s1, s2], [asserted or w, confirmed or w, confirmed or w,
                                        valid or s1], audit or w)

    py, rs = time.time() - 100, time.time() - 40
    good = norm(side(py))
    # Different wall clocks, the same pattern: equal after normalization.
    assert good == norm(side(rs))
    assert good["public.lessons"]["rows"] == [
        [1, "<clock#2>", "<clock#2>", "<clock#2>", "<clock#0>"]]
    assert good["public.store_decisions"]["rows"][0][1]["asserted_at"] == "<clock#2>"
    # valid_time from the newest source, or from now, differs.
    assert norm(side(rs, valid=rs + 1.5)) != good
    assert norm(side(rs, valid=rs + 9.25)) != good
    # an audit not naming its lesson's asserted_at differs
    assert norm(side(rs, audit=rs + 9.5)) != good
    # a confirm that moves asserted_at differs from one that keeps it
    kept = norm(side(py, asserted=py + 9.25, confirmed=py + 20))
    assert norm(side(rs, asserted=rs + 9.25, confirmed=rs + 20)) == kept
    assert norm(side(rs, asserted=rs + 20, confirmed=rs + 20)) != kept
    # explicit seeded stamps compare exactly; an old created_at keeps presence
    old = norm(_lesson_state([1700000000.0], [1700000001.0] * 4, 1700000001.0))
    assert old["public.lessons"]["rows"] == [[1] + [1700000001.0] * 4]
    assert old["public.outcome_signals"]["rows"] == [[1, "<clock>"]]


def test_idle_seconds_compare_within_the_longest_step(harness):
    py = {"isError": False, "value": {"backlog": 1, "idle_seconds": 12.5}}
    assert harness.idle_diffs(py, {"value": {"idle_seconds": 13.4}}, 1.0) == []
    assert harness.idle_diffs(py, {"value": {"idle_seconds": 14.0}}, 1.0) == [
        "idle_seconds: python 12.500 vs rust 14.000 (apart by more than 1.000 s)"]
    assert harness.idle_diffs(py, {"value": {"idle_seconds": -0.1}}, 5.0)[0].endswith(
        "(not both >= 0)")
    assert harness.idle_diffs(py, {"value": {"idle_seconds": None}}, 5.0)
    assert harness.idle_diffs(py, {"value": {}}, 5.0)
    assert harness.idle_diffs({"value": {"idle_seconds": 0.0}},
                              {"value": {"idle_seconds": 0.0}}, 0.0) == []


def test_the_consoles_dream_status_read_compares_idle_like_the_dream_tool(harness):
    """GET /api/dream/status answers svc.dream_status() (web/routes.py),
    whose idle_seconds is now minus the newest entry's ts, read a step apart
    on each side. On a real bank's copy it differed by 0.03 s (partial forced
    run 870fb28fc), so it compares as memory_dream's does: within the longest
    step, then null-or-not. Nothing else in the answer changes."""
    import w2e_console_dream
    assert w2e_console_dream.is_dream_status({"op": "rest", "method": "GET", "path": "/api/dream/status"})
    for other in ({"op": "rest", "method": "GET", "path": "/api/graph"},
                  {"op": "rest", "method": "POST", "path": "/api/dream/status"},
                  {"op": "rest", "method": "GET", "path": "/api/dream/status?x=1"},
                  {"op": "tool", "name": "memory_dream", "args": {"action": "status"}}):
        assert not w2e_console_dream.is_dream_status(other)
    py = {"status": 200, "value": {"backlog": 3, "idle_seconds": 12.5, "dream_cursor": 1700000000.5}}
    rs = {"status": 200, "value": {"backlog": 3, "idle_seconds": 12.53, "dream_cursor": 1700000000.5}}
    assert harness.idle_tokens(py) == harness.idle_tokens(rs)
    assert harness.idle_tokens(py)["value"] == {"backlog": 3, "idle_seconds": "<clock>",
                                               "dream_cursor": 1700000000.5}
    assert harness.idle_tokens(harness.idle_tokens(py)) == harness.idle_tokens(py)  # a re-recorded golden
    assert harness.idle_tokens({"value": {"idle_seconds": None}}) == {"value": {"idle_seconds": None}}
    # Near miss: another key of the answer still compares exactly.
    assert harness.idle_tokens(py) != harness.idle_tokens({**py, "value": {**py["value"], "backlog": 4}})
    # The in-flight and last-run records keep their clocks null-or-not; the
    # rest of each record (trigger, phase, counters, outcome) compares exactly.
    runs = {"value": {"running": {"trigger": "sweep", "started_at": 1700000001.25, "phase": "extract",
                                  "pulled": 1, "done": 0},
                      "last_run": {"trigger": "rest", "started_at": 1700000000.0,
                                   "finished_at": 1700000000.5, "outcome": "finished", "pulled": 2}}}
    assert harness.idle_tokens(runs)["value"] == {
        "running": {"trigger": "sweep", "started_at": "<clock>", "phase": "extract", "pulled": 1, "done": 0},
        "last_run": {"trigger": "rest", "started_at": "<clock>", "finished_at": "<clock>",
                     "outcome": "finished", "pulled": 2}}
    assert harness.idle_tokens({"value": {"running": None, "last_run": None}}) == {
        "value": {"running": None, "last_run": None}}
    moved = {"value": {**runs["value"], "running": {**runs["value"]["running"], "done": 1}}}
    assert harness.idle_tokens(runs) != harness.idle_tokens(moved)
    assert harness.dream_tokens(runs, {})["value"]["running"]["started_at"] == "<clock>"
    # Near miss: a started_at outside those two records still compares exactly.
    other = {"value": {"review": {"started_at": 1700000000.0}}}
    assert harness.idle_tokens(other) == other


def test_run_clocks_never_finish_before_they_start(harness):
    raw = {"rows": {"public.dream_runs": {"columns": ["id", "started_at", "finished_at"],
                                          "rows": [[1, 10.0, 12.0], [2, 20.0, None],
                                                   [3, 30.0, 29.5]]}}}
    assert harness.run_clock_diffs("rust", raw) == [
        "dream run clock (rust bank): finished_at 29.5 before started_at 30.0"]
    answer = {"value": {"runs": [{"id": 1, "started_at": 5.0, "finished_at": 4.0}]}}
    assert harness.run_clock_diffs("python", {"rows": {}}, answer) == [
        "dream run clock (python answer): finished_at 4.0 before started_at 5.0"]


def test_extractor_keys_reach_only_their_own_endpoint(harness):
    from stub_extractor import auth_digest
    scn = {"extractor_keys": {"primary": "kp", "fallback": "kf"}}
    ok = [{"method": "GET", "path": "/health", "authorization": None},
          {"method": "POST", "path": "/fallback/v1/chat/completions",
           "authorization": auth_digest("Bearer kf")},
          {"method": "POST", "path": "/v1/chat/completions",
           "authorization": auth_digest("Bearer kp")}]
    assert harness.extractor_key_diffs("rust", scn, ok) == []
    bad = [{**ok[1], "authorization": auth_digest("Bearer kp")},
           {**ok[0], "authorization": auth_digest("Bearer kp")}]
    diffs = harness.extractor_key_diffs("rust", scn, bad)
    assert len(diffs) == 2 and "expected the fallback key" in diffs[0]
    assert "expected no key" in diffs[1]
    assert harness.extractor_key_diffs("rust", {}, bad) == []
    env = harness.extractor_env({**scn, "extractor": {}}, type("S", (), {
        "base_url": "b", "fallback_base_url": "f"})())
    assert env["PSEUDOLIFE_DREAM_API_KEY"] == "kp"
    assert env["PSEUDOLIFE_DREAM_FALLBACK_API_KEY"] == "kf"


def test_dream_answers_normalize_stall_clocks_and_run_cursors(harness):
    ts = {1700000000.5: "<ts:3>"}
    value = {"stall": {"since": 1.0, "reason": "extractor_error", "last_success_at": None},
             "last_stall": {"since": 2.0, "recovered_at": 3.0},
             "last_dream_extractor": {"which": "primary", "base_url": "http://stub/v1", "at": 4.0},
             "runs": [{"id": 1, "cursor_before": 0.0, "cursor_after": 1700000000.5,
                       "finished_at": 5.0}]}
    out = harness.dream_tokens(value, ts)
    assert out["stall"] == {"since": "<clock>", "reason": "extractor_error",
                            "last_success_at": None}
    assert out["last_stall"]["recovered_at"] == "<clock>"
    assert out["last_dream_extractor"]["at"] == "<clock>"
    assert out["runs"][0] == {"id": 1, "cursor_before": 0.0, "cursor_after": "<ts:3>",
                              "finished_at": "<clock>"}


def test_deep_dream_scenarios_register_their_mutants_and_normalizers(harness, tmp_path):
    names = sorted(n for n in harness.SCENARIOS if n.startswith("dream-deep-"))
    assert names == ["dream-deep-apply", "dream-deep-apply-cautious", "dream-deep-bound",
                     "dream-deep-dry", "dream-deep-exclusion", "dream-deep-snapshot-failed"]
    for n in names:
        # No background tick or sweep may run a deep dream behind the ops.
        assert "auto_tick: false" in harness.SCENARIOS[n]["config"]
        assert "dream:\n    enabled: false" in harness.SCENARIOS[n]["config"]
    deep_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-dream-deep-")]
    assert len(deep_mutants) == 9
    text = (Path(__file__).resolve().parents[1] / "src" / "dream" / "deep.rs").read_text(
        encoding="utf-8")
    assert all(f'"{m}"' in text for m in deep_mutants)
    # Orphan ages compare numerically within 0.1 day, then mask; the
    # snapshot name compares by shape.
    def ages(*days):
        return {"value": {"would_orphan": [{"entity": f"e{i}", "age_days": d}
                                           for i, d in enumerate(days)]}}
    py, rs = ages(1077.3, 0.0, 1077.3), ages(1077.4, 0.0, 1077.3)
    assert harness.orphan_age_diffs(py, rs) == []
    assert [o["age_days"] for o in py["value"]["would_orphan"]] == ["<age>"] * 3
    assert py == rs
    # 100 s apart is under 0.1 day, but a day apart is caught even when the
    # order of ages agrees.
    py, rs = ages(1077.3, 2.0), ages(1076.3, 2.0)
    diffs = harness.orphan_age_diffs(py, rs)
    assert len(diffs) == 1 and "would_orphan[0].age_days" in diffs[0]
    py, rs = ages(1077.3, "x"), ages(1077.3, 2.0)
    assert harness.orphan_age_diffs(py, rs) == []
    assert py["value"]["would_orphan"][1]["age_days"] == "x"
    got = harness.dream_tokens({"snapshot": "graph-20261020-121500.json",
                                "would_orphan": [{"entity": "a", "age_days": 3.1}]}, {})
    assert got["snapshot"] == "<snapshot>"
    assert got["would_orphan"][0]["age_days"] == 3.1
    # The snapshot file op reads the newest file and drops clocks.
    snaps = tmp_path / "data" / "graph_snapshots"
    snaps.mkdir(parents=True)
    (snaps / "graph-20261020-121500.json").write_text('{"entities": []}', encoding="utf-8")
    (snaps / "graph-20261020-121501.json").write_text(
        '{"entities": [{"id": 1, "created_at": 5.5}], "edges": []}', encoding="utf-8")
    v = harness.home_op({"op": "snapshot_file"}, tmp_path)["value"]
    assert v["files"] == 2 and v["name_shape"]
    assert v["tables"]["entities"] == {"columns": ["id", "created_at"], "rows": [[1, "<clock>"]]}


def test_merge_judge_scenarios_isolate_the_judge_and_register_their_mutants(harness):
    names = sorted(n for n in harness.SCENARIOS if n.startswith("judge-merge-"))
    assert names == ["judge-merge-alias", "judge-merge-auto", "judge-merge-auto-reject",
                     "judge-merge-duplicates", "judge-merge-endpoint-errors",
                     "judge-merge-first-moved", "judge-merge-moved",
                     "judge-merge-reconsider", "judge-merge-replay", "judge-merge-same-model",
                     "judge-merge-served-mismatch", "judge-merge-shadow",
                     "judge-merge-tiebreak", "judge-merge-tiebreak-same-model",
                     "judge-merge-tiebreak-skip", "judge-merge-tiebreak-unknown-second",
                     "judge-merge-unencodable", "judge-merge-unknown-served"]
    for n in names:
        scn = harness.SCENARIOS[n]
        config = scn["config"]
        # The sweep's judge runs; every other step a tick would run is off.
        assert "dream:\n    enabled: true" in config
        for off in ("auto_tick: false", "analyzer_file_duplicates: false",
                    'link_judge_mode: "off"', 'junk_judge_mode: "off"',
                    'curation_judge_mode: "off"', 'candidate_judge_mode: "off"',
                    "min_batch: 1000000", "idle_seconds: 1000000000", "infer_outcomes: false"):
            assert off in config, (n, off)
        assert scn["shared_stub"] and n in harness.EXTERNAL_WRITES
        # The proposals land out of band and every such op waits for both
        # judges to settle; no proposal is seeded where a judge could race
        # the first comparison.
        assert all("entity_proposals" not in op.get("sql", "") for op in scn["seed"])
        assert all(op.get("settle") for op in scn["ops"] if op["op"] in ("sql", "restart"))
        # Every scenario asserts the path it is written for on both banks.
        assert any(op.get("expect") for op in scn["ops"]), n
        for op in scn["ops"]:
            if op["op"] == "restart":
                for off in ("auto_tick: false", 'link_judge_mode: "off"'):
                    assert off in op["config"], (n, off)
    judge_mutants = [m for m in harness.MUTANTS if m.startswith("mcp-dream-judge-")]
    assert len(judge_mutants) == 15
    src = Path(__file__).resolve().parents[1] / "src" / "dream"
    text = "".join((src / f).read_text(encoding="utf-8")
                   for f in ("judge.rs", "review_judgments.rs"))
    assert all(f'"{m}"' in text for m in judge_mutants)
    # A decision record's clocks, and its proposal snapshot's verdict
    # clocks, keep only null-or-not; the rest compares exactly.
    rec = {"recorded_at": 1.5, "ended_at": None, "decided_at": 2.5, "dismissed_at": 3.0,
           "fingerprint": "ab", "proposal": {"judged_at": 4.0, "judged3_at": None, "id": 7}}
    assert harness.decision_record_clocks(rec) == {
        "recorded_at": "<clock>", "ended_at": None, "decided_at": "<clock>",
        "dismissed_at": "<clock>", "fingerprint": "ab",
        "proposal": {"judged_at": "<clock>", "judged3_at": None, "id": 7}}
    for col in ("judged_at", "judged2_at", "judged3_at"):
        assert ("entity_proposals", col) in harness.CLOCK
    # A listed decision's recorded_at is a clock only in memory_graph_review's
    # automatic_decisions listing; elsewhere it compares exactly.
    now = time.time()
    a = {"recorded_at": now, "automatic_decisions": [{"recorded_at": now, "state": "applied"}]}
    b = {"recorded_at": now + 1, "automatic_decisions": [{"recorded_at": now + 1,
                                                          "state": "applied"}]}
    harness.normalize_records(a, b)
    assert a["automatic_decisions"] == b["automatic_decisions"]
    assert a["recorded_at"] != b["recorded_at"]


def test_expect_reports_each_bank_that_misses_its_path(harness, monkeypatch):
    import types
    answers = {"py": [(True,), (False,)], "rs": [(True,), (None,)]}

    class Conn:
        def __init__(self, dsn):
            self.dsn = dsn
        def __enter__(self):
            return self
        def __exit__(self, *exc):
            return False
        def execute(self, query):
            return types.SimpleNamespace(fetchone=lambda: answers[self.dsn].pop(0))

    fake = types.SimpleNamespace(connect=lambda dsn, autocommit=True: Conn(dsn))
    monkeypatch.setitem(sys.modules, "psycopg", fake)
    out = harness.expect_diffs({"expect": ["q1", "q2"]}, {"python": "py", "rust": "rs"})
    assert out == ["expect python: q2", "expect rust: q2"]


def test_warmups_are_awaited_per_side_until_each_probe_lands(harness, monkeypatch):
    monkeypatch.setattr(harness.time, "sleep", lambda s: None)
    polls = {"python": 0, "rust": 0}

    def landed(dsn, before):
        polls[dsn] += 1
        return polls[dsn] >= (2 if dsn == "python" else 4)

    sides = {"python": "python", "rust": "rust"}
    assert harness.wait_warmups(sides, {"python": {}, "rust": {}}, landed=landed) == []
    assert polls == {"python": 2, "rust": 4}  # no side is polled once it has landed


def test_a_probe_that_never_lands_is_a_difference_naming_its_side(harness, monkeypatch):
    monkeypatch.setattr(harness.time, "sleep", lambda s: None)
    diffs = harness.wait_warmups({"python": "py", "rust": "rs"}, {"python": {}, "rust": {}},
                                 deadline_s=0, landed=lambda dsn, before: dsn == "py")
    assert diffs == ["warmup: rust's startup probe event did not land within 0s"]


@pytest.mark.parametrize("config,expected", [
    (None, True), ("memory:\n  lessons:\n    enabled: false\n", True),
    ("memory:\n  retrieval_log:\n    enabled: false\n", False),
])
def test_the_probe_is_expected_only_while_the_retrieval_log_is_on(harness, config, expected):
    assert harness.warmup_expected({"config": config}) is expected
    # Every scenario that turns the log off says so in its config.
    assert any(not harness.warmup_expected(s) for s in harness.SCENARIOS.values())


@pytest.mark.parametrize("log_on", [True, False])
def test_the_init_snapshot_waits_for_both_warmups(harness, monkeypatch, tmp_path, log_on):
    events = []

    class Daemon:
        def __init__(self, *args, **kwargs):
            self.port = 1

        def start(self, timeout):
            pass

        def launch(self):  # daemons.start_all launches every arm, then waits
            self.started_at_unix = 0.0  # as Daemon.launch stamps it
            return self

        def wait(self, timeout, stages=None):
            return self

        def stop(self):
            pass

    def warmups(dsns, before):
        events.append("warmup")
        return ["warmup: rust's startup probe event did not land within 300s"]

    config = None if log_on else "memory:\n  retrieval_log:\n    enabled: false\n"
    monkeypatch.setitem(harness.SCENARIOS, "warmup-order",
                        {"config": config, "seed": [], "ops": [harness.sql("SELECT 1")]})
    monkeypatch.setattr(harness, "prepare_template", lambda *a: "template")
    monkeypatch.setattr(harness.pg, "create", lambda name, **kw: name)
    monkeypatch.setattr(harness.dbstate, "dump", lambda dsn: events.append("dump") or {"rows": {}})
    monkeypatch.setattr(harness.daemons, "python_daemon", Daemon)
    monkeypatch.setattr(harness.daemons, "rust_daemon", Daemon)
    monkeypatch.setattr(harness.w1a, "wait_settled", lambda *a, **kw: events.append("settled"))
    monkeypatch.setattr(harness, "wait_warmups", warmups)
    monkeypatch.setattr(harness, "Mcp", lambda port: SimpleNamespace(init=lambda: None))
    monkeypatch.setattr(harness, "run_op", lambda *a: {"isError": False, "value": None})
    monkeypatch.setattr(harness, "normalize_state", lambda state, before, *ts: ({}, {}, {}))
    monkeypatch.setattr(harness, "compare_response", lambda *a: [])
    result = harness._run_scenario("warmup-order", tmp_path / "candidate", tmp_path, "live",
                                   False, {}, None, [])
    init = events.index("settled")
    assert events[:init] == ["dump", "dump"]  # the pre-start states
    assert events[init + 1:] == (["warmup"] if log_on else []) + ["dump"] * 4
    first, second = result["steps"]
    assert first["diffs"] == (warmups(None, None) if log_on else [])
    assert second["diffs"] == []  # reported once, at the init step


@pytest.mark.parametrize("before,prior,issued", [
    ({"rows": {}}, [], 0),
    ({"rows": {"public.retrieval_events": {"columns": ["query_text", "id"],
                                           "rows": [["warmup probe", 1], ["other", 4]]}}}, [1, 4], 0),
    # A real-bank base: its rows are not dumped, but the sequence says which
    # ids every earlier start's probe already took.
    ({"rows": {"public.retrieval_events": {"columns": ["query_text", "id"], "rows": []}},
      "catalog": {"sequences": [["public", "retrieval_events_id_seq", "bigint", 1, 1, 9410],
                                ["public", "entries_id_seq", "bigint", 1, 1, 99999]]}}, [], 9410),
])
def test_a_template_probe_does_not_count_as_this_boots_probe(harness, monkeypatch, before, prior, issued):
    seen = []

    class Conn:
        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

        def execute(self, sql, params):
            seen.append((" ".join(sql.split()), params))
            return SimpleNamespace(fetchone=lambda: None)

    monkeypatch.setitem(sys.modules, "psycopg",
                        SimpleNamespace(connect=lambda dsn, autocommit: Conn()))
    assert harness.warmup_landed("dsn", before) is False
    (sql, params), = seen
    assert "query_text = 'warmup probe'" in sql and "origin = 'search'" in sql
    assert "NOT (id = ANY(%s::bigint[])) AND id > %s" in sql and params == (prior, issued)


def live_config_answer(value, status=200):
    return SimpleNamespace(AUTH=("Authorization", "Bearer fixture"),
                           w1a=SimpleNamespace(call=lambda *args: {"status": status, "json": value}))


def test_live_patch_keeps_applied_restart_and_value_differences_visible(harness):
    original = {"applied": ["memory.surprise_threshold"], "restart_required": [],
                "config_path": "/fixture/python/data/config.yaml", "backup": None}
    result = harness.w2e_live_config.run(harness.w2e_live_config.patch(**{"memory.surprise_threshold": 0.9}), 1, live_config_answer(original))
    assert result["value"] == {**original, "config_path": "<home>/data/config.yaml"}
    restart = {**original, "applied": [], "restart_required": ["memory.surprise_threshold"]}
    assert harness.w2e_live_config.run(harness.w2e_live_config.patch(**{"memory.surprise_threshold": 0.9}), 2, live_config_answer(restart)) != result


@pytest.mark.parametrize("backup", ["/fixture/data/config.yaml.20261103-120000.abcdefgh.bak",
                                    r"C:\fixture\data\config.yaml.20261103-120000.abcdefgh.bak"])
def test_only_a_valid_backup_filename_is_normalized(harness, backup):
    result = harness.w2e_live_config.run({"op": "live_config"}, 1, live_config_answer({
        "config_path": "/fixture/data/config.yaml", "backup": backup}))
    assert result["value"]["backup"] == "<backup>"
    with pytest.raises(AssertionError):
        harness.w2e_live_config.run({"op": "live_config"}, 1, live_config_answer({
            "config_path": "/fixture/data/config.yaml", "backup": "wrong.bak"}))


def test_live_config_refusal_keeps_the_status_and_error_body(harness):
    assert harness.w2e_live_config.run(harness.w2e_live_config.patch(bad=1), 1, live_config_answer({"error": "unknown knob: bad"}, 400)) == {
        "isError": True, "status": 400, "value": {"error": "unknown knob: bad"}}

def test_continued_session_paragraphs_normalize_only_on_an_exact_match(monkeypatch):
    """The declared session-start divergence (the session handoff slot):
    Python's continued-session line and Rust's no-handoff paragraph become
    one token; a handoff value, or any other drift, stays visible."""
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parent))
    hooks = importlib.import_module("w2e_hooks")
    tail = ("Recall with `memory_search` and `memory_lesson_search`; the full briefing is "
            "`pseudolife-mcp briefing` or GET /api/briefing.")
    keep = "Keep passing the episode handle above to every tool that accepts it. "
    py = f"Pseudolife-MCP: compacted session, so the startup memory briefing is not re-sent. {keep}{tail}"
    rs = ("Pseudolife-MCP: compacted session. This session has no handoff yet: keep what it is "
          "doing and what it still owes in its handoff slot with memory_fact_set(entity=\"session:"
          + "a" * 32 + "\", attribute=\"handoff\", value=...); each write replaces the last, and "
          f"the next compaction or resume prints it here. {keep}{tail}")
    head = "Session episode: <ep#1>"
    sep = "\n\n"
    assert hooks._continued_token(head + sep + py) == hooks._continued_token(head + sep + rs)
    assert hooks._continued_token(py) == "<continued-note:compacted:True>"
    # Python's resumed line without a handle keeps its kind and handle flag.
    bare = f"Pseudolife-MCP: resumed session, so the startup memory briefing is not re-sent. {tail}"
    assert hooks._continued_token(bare) == "<continued-note:resumed:False>"
    # Near misses: a short root id, a served handoff, trailing drift.
    for other in (rs.replace("a" * 32, "a" * 12),
                  rs.replace("has no handoff yet", "has a handoff"),
                  py + " Extra."):
        assert hooks._continued_token(other) == other
    assert hooks._continued_token(None) is None


# ---- golden --record-candidate: re-recording a daemon golden from the candidate ----


class _GoldenDaemon:
    def __init__(self, *args, **kwargs):
        self.port = 1

    def start(self, timeout):
        pass

    def stop(self):
        pass


def _w2e_rig(harness, monkeypatch, tmp_path, answers, name="rec-probe", config=None):
    """A fake unseeded scenario ``name`` whose ops answer ``answers`` in turn on
    a fake Rust daemon; its golden lives under ``tmp_path / goldens``."""
    events = []
    goldens = tmp_path / "goldens"
    goldens.mkdir(exist_ok=True)
    monkeypatch.setattr(harness, "GOLDENS", goldens)
    ops = [harness.sql(f"SELECT {i}") for i in range(len(answers))]
    monkeypatch.setitem(harness.SCENARIOS, name, {"config": config, "seed": [], "ops": ops})
    monkeypatch.setattr(harness.pg, "create", lambda name, **kw: name)
    state = {"rows": {}, "catalog": {"sequences": []}}
    monkeypatch.setattr(harness.dbstate, "dump", lambda dsn: state)
    monkeypatch.setattr(harness.daemons, "rust_daemon", _GoldenDaemon)
    monkeypatch.setattr(harness.daemons, "make_home", lambda root, tag, config: root)
    monkeypatch.setattr(harness.w1a, "wait_settled", lambda *a, **kw: None)
    monkeypatch.setattr(harness, "settle_boot_probes",
                        lambda dsn, boots: events.append(("probes", boots)) or [])
    monkeypatch.setattr(harness, "Mcp", lambda port: SimpleNamespace(init=lambda: None))
    queue = list(answers)
    monkeypatch.setattr(harness, "run_op", lambda *a: queue.pop(0))
    monkeypatch.setattr(harness, "normalize_state",
                        lambda raw, before, *ts: (json.loads(json.dumps(raw)), {}, {}))
    binary = tmp_path / "pseudolife-daemon"
    binary.write_bytes(b"candidate")
    return goldens / f"{name}.json", binary, events


def _answer(value):
    return {"isError": False, "value": value}


def _golden_run(harness, tmp_path, name="rec-probe", candidate=None):
    return harness.run_golden(name, tmp_path / "pseudolife-daemon", tmp_path, {}, [], candidate)


def test_w2e_candidate_recording_of_a_new_scenario_writes_only_when_asked(harness, monkeypatch,
                                                                          tmp_path):
    answers = [_answer({"id": 1}), _answer({"id": 2})]
    path, binary, events = _w2e_rig(harness, monkeypatch, tmp_path, list(answers))
    dry = _golden_run(harness, tmp_path, candidate={"write": False})
    assert dry["recorded"] == "new" and not dry["written"] and not path.exists()
    # Both boots' startup probes are settled before step 0 (#1378).
    assert events == [("probes", 1), ("probes", 2)]
    _w2e_rig(harness, monkeypatch, tmp_path, list(answers))
    wrote = _golden_run(harness, tmp_path, candidate={"write": True})
    assert wrote["recorded"] == "new" and wrote["written"]
    golden = json.loads(path.read_text(encoding="utf-8"))
    assert [s.get("response") for s in golden["steps"]] == [None, *answers]
    stamp = golden["recorded_from_candidate"]
    assert stamp["candidate_sha256"] == __import__("hashlib").sha256(b"candidate").hexdigest()
    assert stamp["platform"] in ("windows", "linux") and "commit" in stamp
    # The recording replays green against the same candidate behaviour.
    _w2e_rig(harness, monkeypatch, tmp_path, list(answers))
    replay = _golden_run(harness, tmp_path)
    assert [s["diffs"] for s in replay["steps"]] == [[], [], []]


def test_w2e_candidate_recording_reports_a_change_and_a_dry_run_keeps_the_file(
        harness, monkeypatch, tmp_path):
    path, _, _ = _w2e_rig(harness, monkeypatch, tmp_path, [_answer("before")])
    assert _golden_run(harness, tmp_path, candidate={"write": True})["written"]
    committed = path.read_bytes()
    _w2e_rig(harness, monkeypatch, tmp_path, [_answer("after")])
    dry = _golden_run(harness, tmp_path, candidate={"write": False})
    assert dry["recorded"] == "changed" and any(dry["steps"][1]["diffs"])
    assert path.read_bytes() == committed
    _w2e_rig(harness, monkeypatch, tmp_path, [_answer("before")])
    same = _golden_run(harness, tmp_path, candidate={"write": True})
    assert same["recorded"] == "unchanged" and not same["written"]
    assert path.read_bytes() == committed


def test_w2e_candidate_recording_compares_the_steps_that_still_line_up(harness, monkeypatch,
                                                                       tmp_path):
    path, _, _ = _w2e_rig(harness, monkeypatch, tmp_path, [_answer("kept")])
    assert _golden_run(harness, tmp_path, candidate={"write": True})["written"]
    # The scenario gains an operation: step 1 still compares, step 2 is new.
    _w2e_rig(harness, monkeypatch, tmp_path, [_answer("kept"), _answer("added")])
    dry = _golden_run(harness, tmp_path, candidate={"write": False})
    assert dry["recorded"] == "changed"
    assert "from step 2 on (2 recorded, 3 now)" in dry["ops_changed"]
    assert [s["diffs"] for s in dry["steps"]] == [[], [], []]


@pytest.mark.parametrize("answer", [
    {"isError": True, "value": {"error": "not_implemented", "path": "/api/x"}},
    None,
])
def test_w2e_candidate_recording_refuses_a_deferral_or_a_missing_answer(harness, monkeypatch,
                                                                        tmp_path, answer):
    path, _, _ = _w2e_rig(harness, monkeypatch, tmp_path, [answer])
    r = _golden_run(harness, tmp_path, candidate={"write": True})
    assert r["refused"] and not r["written"] and not path.exists()


def test_w2e_candidate_recording_refuses_a_scenario_that_seeds_from_its_recording(
        harness, monkeypatch, tmp_path):
    _w2e_rig(harness, monkeypatch, tmp_path, [_answer(1)], name="console-dream-probe")
    r = _golden_run(harness, tmp_path, name="console-dream-probe", candidate={"write": True})
    assert "seeds the bank from the recording" in r["refused"]


def test_w2e_oracle_goldens_replay_and_provenance_is_never_compared(harness, monkeypatch,
                                                                    tmp_path):
    path, _, _ = _w2e_rig(harness, monkeypatch, tmp_path, [_answer({"n": 1})])
    oracle = {"scenario": "rec-probe", "normalizers": "harness/w2e.py normalize_state, pack",
              "steps": [{"op": {"op": "init"}, "python": None, "numeric_new": {},
                         "state": {"rows": {}, "catalog": {"sequences": []}}},
                        {"op": harness.sql("SELECT 0"), "python": _answer({"n": 1}),
                         "numeric_new": {}, "state": {"rows": {}, "catalog": {"sequences": []}}}]}
    path.write_text(json.dumps(oracle), encoding="utf-8")
    assert [s["diffs"] for s in _golden_run(harness, tmp_path)["steps"]] == [[], []]
    oracle["recorded_from_candidate"] = {"commit": "f" * 40, "platform": "elsewhere"}
    path.write_text(json.dumps(oracle), encoding="utf-8")
    _w2e_rig(harness, monkeypatch, tmp_path, [_answer({"n": 1})])
    assert [s["diffs"] for s in _golden_run(harness, tmp_path)["steps"]] == [[], []]
    _w2e_rig(harness, monkeypatch, tmp_path, [_answer({"n": 2})])
    assert _golden_run(harness, tmp_path)["steps"][1]["diffs"]  # and a change still shows


def test_boot_probes_are_settled_only_while_the_retrieval_log_is_on(harness, monkeypatch,
                                                                     tmp_path):
    _, _, events = _w2e_rig(harness, monkeypatch, tmp_path, [_answer(1)],
                            config="memory:\n  retrieval_log:\n    enabled: false\n")
    _golden_run(harness, tmp_path, candidate={"write": False})
    assert events == []


def _w1a_case(path="/api/thing", declared=None):
    return {"name": "thing", "method": "GET", "path": path, "headers": {}, "body": None,
            "declared": declared}


def _w1a_raw(status=200, body=None):
    body = {"answer": 1} if body is None else body
    return {"status": status, "headers": {"content-type": "application/json; charset=utf-8"},
            "json": body, "raw": json.dumps(body)}


def _w1a(monkeypatch, tmp_path):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parent))
    w1a = importlib.import_module("run")
    monkeypatch.setattr(w1a, "GOLDENS", tmp_path / "goldens")
    monkeypatch.setattr(w1a, "_DATABASE_TURN_MARKER", tmp_path / "no-database-turn")
    binary = tmp_path / "pseudolife-daemon"
    binary.write_bytes(b"candidate")
    return w1a, binary


def _w1a_record(w1a, binary, golden, raw, *, write, case=None, diffs=()):
    case = case or _w1a_case()
    rows = [{"case": case["name"], "diffs": list(diffs), "_candidate": (case, raw)}]
    return w1a.record_from_candidate(None, "probe", golden, rows, [], [], None, False, binary, write)


def test_w1a_candidate_recording_writes_a_golden_replay_accepts(monkeypatch, tmp_path):
    w1a, binary = _w1a(monkeypatch, tmp_path)
    dry = _w1a_record(w1a, binary, None, _w1a_raw(), write=False)
    assert dry == {"recorded": "new", "written": False}
    assert not (tmp_path / "goldens" / "probe.json").exists()
    wrote = _w1a_record(w1a, binary, None, _w1a_raw(), write=True)
    assert wrote == {"recorded": "new", "written": True}
    golden = w1a.load_golden("probe")
    assert golden["recorded_from_candidate"]["platform"] in ("windows", "linux")
    row = w1a.compare_case(_w1a_case(), golden["responses"][0], w1a.golden_scrub(_w1a_raw()),
                           golden=True)
    assert row["diffs"] == []
    other = w1a.compare_case(_w1a_case(), golden["responses"][0],
                             w1a.golden_scrub(_w1a_raw(body={"answer": 2})), golden=True)
    assert other["diffs"]


def test_w1a_candidate_recording_classes_changes_and_refuses_undeclared_deferrals(monkeypatch,
                                                                                  tmp_path):
    w1a, binary = _w1a(monkeypatch, tmp_path)
    committed = {"responses": [{}], "db_state": None}
    assert _w1a_record(w1a, binary, committed, _w1a_raw(), write=False)["recorded"] == "unchanged"
    changed = _w1a_record(w1a, binary, committed, _w1a_raw(), write=False, diffs=["status"])
    assert changed == {"recorded": "changed", "written": False}
    deferred = _w1a_raw(501, {"error": w1a.NOT_IMPLEMENTED, "path": "/api/thing"})
    deferred["headers"].update({"cache-control": "no-store", "x-content-type-options": "nosniff"})
    refused = _w1a_record(w1a, binary, committed, deferred, write=True, diffs=["status"])
    assert "deferral" in refused["refused"] and not refused["written"]
    assert not (tmp_path / "goldens" / "probe.json").exists()
    # A declared case's 501 is asserted by the replay itself, not the golden.
    declared = _w1a_record(w1a, binary, committed, deferred, write=False,
                           case=_w1a_case(declared="owned by a later slice"), diffs=["status"])
    assert "refused" not in declared


def test_record_candidate_flags_belong_to_golden_mode(monkeypatch, tmp_path):
    w1a, binary = _w1a(monkeypatch, tmp_path)
    for argv in (["live", "--record-candidate"], ["golden", "--write"],
                 ["golden", "--record-candidate", "--record"]):
        monkeypatch.setattr(sys, "argv", ["run.py", *argv, "--rust-bin", str(binary)])
        with pytest.raises(SystemExit) as refused:
            w1a.main()
        assert refused.value.code == 2


def test_golden_replay_treats_extension_versions_as_fixture_metadata(harness):
    recorded = {"rows": {}, "catalog": {"extensions": [["vector", "0.8.7", "public"]]}}
    here = {"rows": {}, "catalog": {"extensions": [["vector", "0.8.6", "public"]]}}
    assert harness.state_and_events_diff(recorded, here)  # raw, the server shows
    assert harness.state_and_events_diff(harness.fixture_extension_versions(recorded),
                                         harness.fixture_extension_versions(here)) == []
    moved = {"rows": {}, "catalog": {"extensions": [["vector", "0.8.6", "elsewhere"]]}}
    assert harness.state_and_events_diff(harness.fixture_extension_versions(recorded),
                                         harness.fixture_extension_versions(moved))


def test_w2e_candidate_recording_refuses_a_run_whose_boot_probes_did_not_land(
        harness, monkeypatch, tmp_path):
    path, _, _ = _w2e_rig(harness, monkeypatch, tmp_path, [_answer(1)])
    monkeypatch.setattr(harness, "settle_boot_probes",
                        lambda dsn, boots: ["warmup: 1 of 2 boots' startup probe events landed"])
    r = _golden_run(harness, tmp_path, candidate={"write": True})
    assert "fails a check replay makes regardless" in r["refused"] and not path.exists()


def test_w1a_candidate_recording_classes_an_added_case_and_refuses_independent_failures(
        monkeypatch, tmp_path):
    w1a, binary = _w1a(monkeypatch, tmp_path)
    one = {"responses": [], "db_state": None}  # the golden predates the case
    rows = [{"case": "thing", "diffs": [], "_candidate": (_w1a_case(), _w1a_raw())}]
    out = w1a.record_from_candidate(None, "probe", one, rows, [], [], None, False, binary, True)
    assert out == {"recorded": "changed", "written": True}
    rows = [{"case": "thing", "diffs": [], "_candidate": (_w1a_case(), _w1a_raw())}]
    bad = w1a.record_from_candidate(None, "probe", one, rows, ["rust changed bank: x"],
                                    ["rust changed bank: x"], None, False, binary, True)
    assert "fails a check replay makes regardless" in bad["refused"]


def test_w1a_candidate_recording_keeps_the_fixed_session_end_contract(monkeypatch, tmp_path):
    w1a, binary = _w1a(monkeypatch, tmp_path)
    oracle, want = w1a.session_end_contract()
    case = {**_w1a_case("/api/hooks/session-end"), "method": "POST",
            "session_end_invalid_json": True}
    rows = [{"case": "thing", "diffs": [], "_candidate": (case, want)}]
    out = w1a.record_from_candidate(None, "probe", None, rows, [], [], None, False, binary, True)
    assert out == {"recorded": "new", "written": True}
    golden = w1a.load_golden("probe")
    assert golden["responses"][0]["status"] == 200  # the oracle side of the contract
    assert w1a.compare_case(case, golden["responses"][0], w1a.golden_scrub(want),
                            golden=True)["diffs"] == []
