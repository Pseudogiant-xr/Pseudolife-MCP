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


@pytest.mark.parametrize("args", [["live"], ["oracle"], ["mutants"], ["golden", "--record"],
                                  ["golden", "--rec"], ["golden", "--record-cand"],
                                  ["--record"], ["golden", "--record", "--write"]])
def test_oracle_modes_refuse_before_database_turn(harness, monkeypatch, capsys, args):
    module = harness.w1a
    marker = SimpleNamespace(exists=lambda: pytest.fail("checked database turn"))
    monkeypatch.setattr(module, "_DATABASE_TURN_MARKER", marker)
    monkeypatch.setattr("subprocess.run", lambda *a, **kw: pytest.fail("started a subprocess"))
    binary = [] if args == ["--record"] else ["--rust-bin", "unused"]
    monkeypatch.setattr(sys, "argv", ["run", *args, *binary])
    with pytest.raises(SystemExit) as refused:
        module.main()
    assert refused.value.code == 2
    error = capsys.readouterr().err
    assert "retired" in error and "--record-candidate" in error and "golden" in error
    if args[-1] in ("--rec", "--record-cand"):
        assert "unrecognized arguments" in error


@pytest.mark.parametrize("argv,named", [
    (["golden", "--rust-bin", "unused", "--only", "counters-restore"], "invalid choice: 'golden'"),
    (["live", "--rust-bin", "unused"], "--only"),
    (["live", "--rust-bin", "unused", "--only", "store-reaper"], "invalid choice: 'store-reaper'"),
    (["live", "--only", "counters-restore"], "--rust-bin"),
])
def test_w2e_refuses_what_it_cannot_run_before_the_database_turn(harness, monkeypatch, capsys, argv, named):
    marker = SimpleNamespace(exists=lambda: pytest.fail("checked database turn"))
    monkeypatch.setattr(harness, "_DATABASE_TURN_MARKER", marker)
    monkeypatch.setattr(sys, "argv", ["w2e", *argv])
    with pytest.raises(SystemExit) as refused:
        harness.main()
    assert refused.value.code == 2
    assert named in capsys.readouterr().err


def test_w2e_keeps_only_the_clean_exit_and_queue_judge_scenarios(harness):
    assert harness.SCENARIOS.keys() - harness._QUEUE_JUDGES.keys() == {
        "counters-restore", "search-after-restart"}
    assert len(harness._QUEUE_JUDGES) == 16


@pytest.mark.parametrize("driver,scenario,args", [
    ("run", "sweep-pruning", ["live"]),
    ("run", "sweep-pruning", ["golden"]),
    ("run", "sweep-pruning", ["golden", "--record-candidate"]),
    ("w2e", "counters-restore", ["live"]),
    ("w2e", "counters-restore", ["mutants"]),
])
def test_native_controls_reach_setup(harness, monkeypatch, driver, scenario, args):
    module = importlib.import_module(driver)

    def setup():
        raise FixtureFailure("native setup")

    monkeypatch.setattr(module.daemons, "scratch_root", setup)
    monkeypatch.setattr(sys, "argv", [driver, *args, "--rust-bin", "unused", "--only", scenario])
    with pytest.raises(FixtureFailure, match="native setup"):
        module.main()


class FixtureFailure(RuntimeError):
    pass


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
    arguments = [driver, *(["live", "--only", "counters-restore"] if driver == "w2e" else []),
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
    arguments = [driver, *(["live", "--only", "counters-restore"] if driver == "w2e" else []),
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
    monkeypatch.setattr(w2e_shutdown_seed, "replay", lambda dsn, name: None)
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
    assert result["pins"] == {"fixture_values": False, "fixture_vectors": False}
    assert any("expected 1.0" in d for d in diffs[1]) is differs
    # The second store has neighbours under an unknown model: range only.
    assert not any("expected" in d for d in diffs[2])


@pytest.mark.parametrize("scenario", ["counters-restore", "search-after-restart"])
def test_clean_exit_uses_native_lifecycle_runner(harness, monkeypatch, tmp_path, scenario):
    def native(name, config, tag, binary, root, owned, mutant):
        assert name == scenario
        assert config is harness.SCENARIOS[scenario]
        assert tag == scenario.replace("-", "_")
        assert root == tmp_path
        return {"scenario": name, "steps": [], "stats": {}}

    monkeypatch.setattr(harness, "run_clean_lifecycle", native, raising=False)
    result = harness.run_scenario(scenario, tmp_path / "candidate", tmp_path)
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


@pytest.mark.parametrize("stage", ["create", "snapshot", "arm-start"])
def test_failure_cleans_only_this_scenarios_databases(harness, monkeypatch, tmp_path, stage):
    import w2e_shutdown_seed
    h = harness
    prior = h.pg.name("pl_cf_w2e_prior")
    present, dropped, daemons = {prior}, [], []
    monkeypatch.setitem(h.SCENARIOS, "cleanup",
                        {"clean_stop": True, "config": None, "seed": [], "ops": []})
    monkeypatch.setattr(w2e_shutdown_seed, "replay", lambda dsn, name: None)

    def create(name, **kwargs):
        present.add(name)
        if stage == "create":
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
            if stage == "arm-start":
                raise FixtureFailure(stage)
            return self

        def stop(self):
            self.stopped = True

    monkeypatch.setattr(h.pg, "create", create)
    monkeypatch.setattr(h.pg, "drop", drop)
    monkeypatch.setattr(h.dbstate, "dump", dump)
    monkeypatch.setattr(h.daemons, "rust_daemon", Daemon)
    monkeypatch.setattr(h.w1a, "wait_settled", lambda *args, **kwargs: None)
    monkeypatch.setattr(h, "Mcp", lambda port: SimpleNamespace(init=lambda: None))
    with pytest.raises(FixtureFailure, match=stage):
        h.run_scenario("cleanup", tmp_path / "candidate", tmp_path)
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
        assert scn["shared_stub"] is True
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
        assert scn["shared_stub"] is True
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
        assert scn["shared_stub"] is True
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
                          {"catalog": state["catalog"]}, origin, {}, hashes)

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


def test_run_clocks_never_finish_before_they_start(harness):
    raw = {"rows": {"public.dream_runs": {"columns": ["id", "started_at", "finished_at"],
                                          "rows": [[1, 10.0, 12.0], [2, 20.0, None],
                                                   [3, 30.0, 29.5]]}}}
    assert harness.run_clock_diffs("rust", raw) == [
        "dream run clock (rust bank): finished_at 29.5 before started_at 30.0"]
    answer = {"value": {"runs": [{"id": 1, "started_at": 5.0, "finished_at": 4.0}]}}
    assert harness.run_clock_diffs("python", {"rows": {}}, answer) == [
        "dream run clock (python answer): finished_at 4.0 before started_at 5.0"]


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


def test_decision_record_clocks_keep_only_presence(harness):
    # A decision record's clocks, and its proposal snapshot's verdict
    # clocks, keep only null-or-not; the rest compares exactly.
    rec = {"recorded_at": 1.5, "ended_at": None, "decided_at": 2.5, "dismissed_at": 3.0,
           "fingerprint": "ab", "proposal": {"judged_at": 4.0, "judged3_at": None, "id": 7}}
    assert harness.decision_record_clocks(rec) == {
        "recorded_at": "<clock>", "ended_at": None, "decided_at": "<clock>",
        "dismissed_at": "<clock>", "fingerprint": "ab",
        "proposal": {"judged_at": "<clock>", "judged3_at": None, "id": 7}}
    # A listed decision's recorded_at is a clock only in memory_graph_review's
    # automatic_decisions listing; elsewhere it compares exactly.
    now = time.time()
    a = {"recorded_at": now, "automatic_decisions": [{"recorded_at": now, "state": "applied"}]}
    b = {"recorded_at": now + 1, "automatic_decisions": [{"recorded_at": now + 1,
                                                          "state": "applied"}]}
    harness.normalize_records(a, b)
    assert a["automatic_decisions"] == b["automatic_decisions"]
    assert a["recorded_at"] != b["recorded_at"]


def test_the_snapshot_file_op_reads_the_newest_file_and_drops_clocks(harness, tmp_path):
    assert harness.dream_tokens({"snapshot": "graph-20261020-121500.json"}, {}) == {
        "snapshot": "<snapshot>"}
    snaps = tmp_path / "data" / "graph_snapshots"
    snaps.mkdir(parents=True)
    (snaps / "graph-20261020-121500.json").write_text('{"entities": []}', encoding="utf-8")
    (snaps / "graph-20261020-121501.json").write_text(
        '{"entities": [{"id": 1, "created_at": 5.5}], "edges": []}', encoding="utf-8")
    v = harness.home_op({"op": "snapshot_file"}, tmp_path)["value"]
    assert v["files"] == 2 and v["name_shape"]
    assert v["tables"]["entities"] == {"columns": ["id", "created_at"], "rows": [[1, "<clock>"]]}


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


@pytest.mark.parametrize("before,prior,issued", [
    ({"rows": {}}, [], 0),
    ({"rows": {"public.retrieval_events": {"columns": ["query_text", "id"],
                                           "rows": [["warmup probe", 1], ["other", 4]]}}}, [1, 4], 0),
    # No rows left, but the sequence says which ids earlier probes took.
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


def test_the_report_survives_a_later_scenarios_error(harness, monkeypatch, tmp_path):
    ran = []

    def scenario(name, *args, **kwargs):
        ran.append(name)
        if len(ran) == 2:
            raise RuntimeError("second scenario failed")
        return {"scenario": name, "steps": [{"step": 0, "op": {}, "diffs": []}], "stats": {}}

    names = ["counters-restore", "search-after-restart"]
    output = tmp_path / "partial.json"
    monkeypatch.setattr(harness, "run_root", lambda: tmp_path)
    monkeypatch.setattr(harness, "run_scenario", scenario)
    monkeypatch.setattr(sys, "argv", ["w2e", "live", "--rust-bin", str(tmp_path / "daemon"),
                                      "--out", str(output), "--only", *names])
    with pytest.raises(RuntimeError, match="second scenario failed"):
        harness.main()
    saved = json.loads(output.read_text(encoding="utf-8"))
    assert saved["complete"] is False and saved["planned_scenarios"] == names
    assert [r["scenario"] for r in saved["scenarios"]] == names[:1]


def test_the_daemon_keeps_the_provisioned_reranker_after_the_environment_scrub(harness, monkeypatch, tmp_path):
    root = str(tmp_path / "models/reranker")
    monkeypatch.setenv("PSEUDOLIFE_DAEMON_RERANK_DIR", root)
    env = harness.daemons.base_env(tmp_path, harness.w1a.rust_env({}))
    assert env["PSEUDOLIFE_DAEMON_RERANK_DIR"] == root


# ---- golden --record-candidate: re-recording a daemon golden from the candidate ----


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
