"""Early HTTP witnesses finish before readiness gates the bank snapshot."""
import copy
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "rust" / "daemon" / "harness"))
import run


class Early(run.Scenario):
    """Asks before the daemon has settled, like none of the registered
    scenarios whose cases ``run.py`` sends itself."""
    name = "early"
    settle = False
    env = {"PSEUDOLIFE_MCP_TOKEN": "singular", "PSEUDOLIFE_MCP_TOKENS": "mapped:alice"}

    def cases(self):
        return [run.case(f"early {i}", "GET", "/nope") for i in range(3)]


class EarlyMapped(Early):
    """No singular token: the first of the map's tokens settles it."""
    env = {"PSEUDOLIFE_MCP_TOKENS": "mapped:alice,second:bob"}


class Refused(Early):
    """Never initializes, so nothing waits for it."""
    name = "refused"
    snapshot_settle = False


@pytest.fixture
def snapshot_harness(monkeypatch, tmp_path):
    events = []
    initialized = set()
    empty = {"catalog": {"sequences": []}, "rows": {}}
    complete = dict(empty, catalog={"sequences": [["public", "entries_id_seq", "bigint", 1, 1, None]]})
    ports = {"python": 1, "rust": 2}

    def daemon(side, home):
        return SimpleNamespace(port=ports[side], cwd=home,
                               launch=lambda: None,
                               wait=lambda timeout, stages=None: events.append(("start", side, stages)),
                               stop=lambda: events.append(("stop", side)))

    def dump(dsn):
        events.append(("dump", dsn))
        return copy.deepcopy(complete if dsn in initialized else empty)

    def wait(selected, **kwargs):
        events.append(("wait", selected, kwargs))
        initialized.update(side for side, port in ports.items() if port in selected)

    def call(port, method, path, headers=(), *args, **kwargs):
        events.append(("request", port))
        return {"status": 200, "headers": {}, "json": {"ok": True}}

    monkeypatch.setattr(run.pg, "name", lambda label: label)
    monkeypatch.setattr(run.pg, "create", lambda name, **kw: name)
    monkeypatch.setattr(run.pg, "dsn", lambda name: "rust" if name.endswith("_rs") else "python")
    monkeypatch.setattr(run.daemons, "make_home", lambda *args: tmp_path)
    monkeypatch.setattr(run.daemons, "python_daemon", lambda home, *args: daemon("python", home))
    monkeypatch.setattr(run.daemons, "rust_daemon", lambda binary, home, *args: daemon("rust", home))
    monkeypatch.setattr(run.dbstate, "dump", dump)
    monkeypatch.setattr(run, "wait_settled", wait)
    monkeypatch.setattr(run, "call", call)
    monkeypatch.setattr(run, "GOLDENS", tmp_path / "goldens")
    run.GOLDENS.mkdir()
    return events, complete


@pytest.mark.parametrize("scenario", [Early, EarlyMapped])
@pytest.mark.parametrize("mode", ["live", "golden", "candidate"])
def test_early_requests_then_settle_then_snapshot_and_record(snapshot_harness, tmp_path, scenario, mode):
    events, complete = snapshot_harness
    scn = scenario()
    cases = scn.cases()
    if mode == "golden":
        # Preserve the real recorder/comparator; only the daemons and PG are fake.
        rows = [{"_python": {"status": 200, "headers": {}, "json": {"ok": True}}} for c in cases]
        run.save_golden(scn.name, rows, complete)
    binary = tmp_path / "daemon"
    binary.write_bytes(b"candidate")
    if mode == "candidate":
        result = run._run_scenario(scn, binary, tmp_path, "golden", candidate={"write": True})
    else:
        result = run._run_scenario(scn, binary, tmp_path, mode)
    assert not result["db_diffs"]
    wait_index = next(i for i, event in enumerate(events) if event[0] == "wait")
    assert all(i < wait_index for i, event in enumerate(events) if event[0] == "request")
    assert all(i > wait_index for i, event in enumerate(events) if event[0] == "stop")
    assert all(i > wait_index for i, event in enumerate(events) if event[0] == "dump" and event[1] in {"python", "rust"})
    expected_ports = [1, 2] if mode == "live" else [2]
    assert events[wait_index][1] == expected_ports
    assert events[wait_index][2]["timeout"] > 0
    assert events[wait_index][2]["token"] == ("singular" if scenario is Early else "mapped")
    if mode == "candidate":
        assert result["written"], result.get("refused")
        assert run.load_golden(scn.name)["db_state"] == run.golden_scrub(complete)


@pytest.mark.parametrize("scenario", [Refused, run.BodyLimits, run.StaticBuild, run.SecurityOpen])
def test_uninitializable_scenarios_keep_bank_comparisons_without_wait(snapshot_harness, tmp_path, scenario):
    events, _ = snapshot_harness
    scn = scenario()
    scn.prepare_template = lambda dsn: None
    scn.timeline = lambda procs, holders: []
    scn.cases = lambda: [run.case("refusal witness", "GET", "/nope")]
    scn.normalize_db = lambda state, before, side: state
    result = run._run_scenario(scn, tmp_path / "daemon", tmp_path, "live")
    assert not any(event[0] == "wait" for event in events)
    assert not result["db_diffs"]
    snapshots = [event[1] for event in events if event[0] == "dump"]
    assert snapshots[-2:] == ["python", "rust"]


def test_snapshot_timeout_is_a_failure_and_stops_both_arms(snapshot_harness, tmp_path, monkeypatch):
    events, _ = snapshot_harness
    monkeypatch.setattr(run, "wait_settled", lambda *a, **kw: (_ for _ in ()).throw(RuntimeError("not settled")))
    with pytest.raises(RuntimeError, match="not settled"):
        run._run_scenario(Early(), tmp_path / "daemon", tmp_path, "live")
    assert {event[1] for event in events if event[0] == "stop"} == {"python", "rust"}
    assert not any(event[0] == "dump" and event[1] in {"python", "rust"} for event in events)


@pytest.mark.parametrize("scenario", [Refused, run.BodyLimits, run.SecurityOpen])
def test_no_wait_policy_still_detects_bank_changes(snapshot_harness, tmp_path, monkeypatch, scenario):
    scn = scenario()
    scn.prepare_template = lambda dsn: None
    scn.timeline = lambda procs, holders: []
    scn.cases = lambda: [run.case("refusal witness", "GET", "/nope")]
    scn.normalize_db = lambda state, before, side: state
    dump = run.dbstate.dump

    def changed(dsn):
        state = dump(dsn)
        if dsn == "rust":
            state["catalog"]["unexpected_table"] = ["mutation"]
        return state

    monkeypatch.setattr(run.dbstate, "dump", changed)
    result = run._run_scenario(scn, tmp_path / "daemon", tmp_path, "live")
    assert result["db_diffs"]


@pytest.mark.parametrize("mutate_catalog", [False, True])
def test_sweep_compares_the_rust_snapshot_without_waiting(
        snapshot_harness, tmp_path, monkeypatch, mutate_catalog):
    events, _ = snapshot_harness
    seed = {"catalog": {"sequences": []}, "rows": {
        "public.meta": {"columns": ["key", "value"], "rows": [["writer_lease_epoch", 1]]},
        "public.dream_runs": {"columns": ["id", "status", "started_at"],
                              "rows": [[10, "running", 101.0], [11, "running", 102.0],
                                       [12, "committed", 103.0], [9, "running", 100.0]]},
        "public.dream_run_slots": {"columns": ["id", "run_id"],
                                   "rows": [[10, 10], [11, 11], [12, 12], [9, 9]]},
        "public.retrieval_events": {"columns": ["id", "created_at"],
                                    "rows": [[1, 100.0], [2, 9000000000000.0]]},
        "public.lesson_search_events": {"columns": ["id", "created_at"],
                                        "rows": [[1, 100.0], [2, 9000000000000.0]]},
    }}
    pruned = copy.deepcopy(seed)
    pruned["rows"]["public.meta"]["rows"] = [["writer_lease_epoch", 2]]
    pruned["rows"]["public.dream_runs"]["rows"] = [[11, "failed", 102.0], [12, "committed", 103.0]]
    pruned["rows"]["public.dream_run_slots"]["rows"] = [[11, 11], [12, 12]]
    pruned["rows"]["public.retrieval_events"]["rows"] = [[2, 9000000000000.0]]
    pruned["rows"]["public.lesson_search_events"]["rows"] = [[2, 9000000000000.0]]

    def dump(dsn):
        events.append(("dump", dsn))
        state = copy.deepcopy(pruned if dsn == "rust" else seed)
        if mutate_catalog and dsn == "rust":
            state["catalog"]["unexpected_table"] = ["mutation"]
        return state

    def refuse_python(*args):
        pytest.fail("the native pruning scenario started a Python daemon")

    scn = run.SCENARIOS["sweep-pruning"]()
    scn.prepare_template = lambda dsn: setattr(scn, "before", copy.deepcopy(seed))
    witness = run.case("pruning milestone", "OBSERVE", "/background/sweep-state")
    witness["_answers"] = (None, {"status": 200})
    scn.timeline = lambda procs, holders: [witness]
    scn.normalize_db = lambda state, before, side: state
    monkeypatch.setattr(run.dbstate, "dump", dump)
    monkeypatch.setattr(run.daemons, "python_daemon", refuse_python)
    if mutate_catalog:
        with pytest.raises(RuntimeError, match="unexpected_table"):
            run._run_scenario(scn, tmp_path / "daemon", tmp_path, "live")
    else:
        result = run._run_scenario(scn, tmp_path / "daemon", tmp_path, "live")
        assert not result["db_diffs"]
    assert [event[1] for event in events if event[0] == "dump"] == [
        f"pl_cf_{run.pg.SLICE}_sweep_pruning_t", "rust",
    ]
    assert [event[1] for event in events if event[0] == "start"] == ["rust"]
    assert not any(event[0] == "wait" for event in events)
