"""Exact JSON number tokens must survive portable golden recording."""
import json

import pytest

import golden_values
import run


def response(token):
    raw = '{"entries": [{"timestamp": ' + token + '}]}'
    return {"status": 200, "headers": {}, "json": json.loads(raw), "raw": raw}


@pytest.mark.parametrize("expected,mutant", [
    ("-847044394961070.2", "-847044394961070.3"),
    ("93026504287663.12", "93026504287663.13"),
    ("1000000000000000.2", "1000000000000000.3"),
])
def test_golden_float_token_mutant(tmp_path, monkeypatch, expected, mutant):
    c = run.case("json-float-shortest-ties", "GET", "/api/search?q=tie")
    oracle, candidate = response(expected), response(mutant)
    assert oracle["json"] == candidate["json"]
    assert run.compare_case(c, oracle, candidate)["diffs"]
    monkeypatch.setattr(run, "GOLDENS", tmp_path)
    run.save_golden("float-tie", [{"_python": oracle}], None)
    recorded = run.load_golden("float-tie")["responses"][0]
    assert "raw" not in recorded
    assert run.compare_case(c, recorded, run.golden_scrub(oracle))["diffs"] == []
    assert run.compare_case(c, recorded, run.golden_scrub(candidate))["diffs"]


def test_recording_is_portable_idempotent_and_keeps_only_exact_tokens(monkeypatch):
    monkeypatch.setattr(golden_values, "_machine_paths", lambda: ["/private/home"])
    raw = '{"path": "/private/home/data", "free": "<free text>", "a.b": [1.00, 9007199254740993]}'
    oracle = {"status": 200, "headers": {}, "json": json.loads(raw), "raw": raw}
    recorded = run.golden_scrub(oracle)
    assert "/private/home" not in json.dumps(recorded)
    assert recorded["number_tokens"] == [
        {"path": ["a.b", 0], "token": "1.00"},
        {"path": ["a.b", 1], "token": "9007199254740993"},
    ]
    assert run.golden_scrub(recorded) == recorded


def test_search_free_scores_and_replay_seed_clocks_remain_free():
    c = run.case("seeded", "GET", "/api/search?q=memory")
    def answer(ts, score):
        raw = '{"entries": [{"timestamp": ' + ts + ', "score": ' + score + ', "access_count": 1}]}'
        return {"status": 200, "headers": {}, "json": json.loads(raw), "raw": raw}
    oracle = answer("1.10", "0.3")
    candidate = answer("2.20", "0.4")
    recorded = run.golden_scrub(run.normalize_response(oracle, c["path"], []))
    actual = run.golden_scrub(candidate)
    assert run.compare_case(c, recorded, actual)["diffs"]
    assert run.compare_case(c, run.seed_clock_scrub(recorded), run.seed_clock_scrub(actual))["diffs"] == []


@pytest.mark.parametrize("token", ["-0.0", "1e0", "9007199254740993"])
def test_missing_token_evidence_cannot_pass_new_recording(token):
    c = run.case("missing evidence", "GET", "/api/search?q=memory")
    oracle = run.golden_scrub(response(token))
    candidate = {k: v for k, v in oracle.items() if k != "number_tokens"}
    assert run.compare_case(c, oracle, candidate)["diffs"]


def test_explicit_fixture_artifacts_override_callers_real_model(monkeypatch):
    monkeypatch.setenv("PSEUDOLIFE_DAEMON_ONNX_DIR", "/real-model")
    monkeypatch.setenv("ORT_DYLIB_PATH", "/real-runtime")
    fixture = {"PSEUDOLIFE_DAEMON_ONNX_DIR": "/fixture-model", "ORT_DYLIB_PATH": "/fixture-runtime"}
    assert run.rust_env(fixture) == {**fixture, "PSEUDOLIFE_DAEMON_STATIC_DIR": str(run.REPO / "frontend/dist")}


@pytest.mark.parametrize("name,status,body", [
    ("coordination hub (authenticated)", 401, {"error": "agent_required"}),
    ("api agents coordination view", 200, {"agents": []}),
])
def test_foundation_compares_implemented_board_routes(name, status, body):
    import run as foundation

    case = next(c for c in foundation.Tokens().cases() if c["name"] == name)
    response = {"status": status, "headers": {}, "json": body}
    result = foundation.compare_case(case, response, response)
    assert not result["diffs"], result["diffs"]
    assert result["declared"] is None


@pytest.mark.parametrize("invalid", [False, True])
def test_foundation_snapshot_clock_is_validated_per_request(invalid):
    import run as foundation

    case = next(c for c in foundation.Tokens().cases() if c["name"] == "api agents coordination view")
    py = {"status": 200, "headers": {}, "json": {"snapshot_at": 1000.2},
          "_clock_window": [1000.0, 1000.5]}
    rs = {"status": 200, "headers": {}, "json": {"snapshot_at": 2000.2},
          "_clock_window": [2000.0, 2000.5]}
    if invalid:
        py["json"]["snapshot_at"] = rs["json"]["snapshot_at"] = 99.0
        rs["_clock_window"] = py["_clock_window"]
    assert bool(foundation.compare_case(case, py, rs)["diffs"]) is invalid
