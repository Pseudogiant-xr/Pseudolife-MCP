"""The MCP gate records the text block verbatim, including empty search results."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import tempfile
from threading import Barrier
from types import SimpleNamespace

import pytest

from evals import regression_gate as rest, retained_daemon
from evals.retained_daemon import BenchError


def response(payload, **changes):
    result = {"isError": False, "structuredContent": payload,
              "content": [{"type": "text", "text": json.dumps(payload, indent=3)}], **changes}
    return {"status": 200, "headers": [("content-type", "application/json")],
            "body": json.dumps({"jsonrpc": "2.0", "id": 3, "result": result}).encode()}


EMPTY = {"query": "river", "count": 0, "entries": [], "cortex": [], "low_confidence": True}


@pytest.mark.parametrize("reply", [
    response(EMPTY, isError=True), response(EMPTY, content=[]),
    response(EMPTY, structuredContent={}), response({}), response(dict(EMPTY, query="elsewhere")),
    response(dict(EMPTY, count=1)), response(dict(EMPTY, trace=None)),
    response(dict(EMPTY, entries=[{"text": "full", "timestamp": 42, "id": 1, "score": 1,
                                  "source": "bench", "date": "2026-01-01"}], count=1)),
    response(dict(EMPTY, cortex=[{}])), response(dict(EMPTY, low_confidence=0)),
    {"status": 503}, {"status": 200, "headers": [], "body": b"{"},
])
def test_invalid_search_is_never_an_empty_context(reply):
    from evals import regression_gate_mcp as gate

    session = SimpleNamespace(tool=lambda *args: reply, next_id=3)
    with pytest.raises(BenchError, match="memory_search"):
        gate.search(session, "river")


def stub_banks(tmp_path, monkeypatch, on_open=lambda: None, scratch=None):
    from evals import regression_gate_mcp as gate

    setup = retained_daemon.DaemonSetup(tmp_path / "daemon", "a" * 40, tmp_path / "graph",
                                        tmp_path / "ort", scratch or tmp_path / "scratch")
    setup.onnx_dir.mkdir()
    for path in (setup.binary, setup.ort_library, setup.onnx_dir / "model"):
        path.write_bytes(b"original")

    @contextmanager
    def bank(self, config):
        self.scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=self.scratch) as home:
            (Path(home) / "daemon.log").touch()
            on_open()
            session = SimpleNamespace(tool=lambda *args: response(EMPTY), next_id=3)
            yield SimpleNamespace(session=session)

    monkeypatch.setattr(type(setup), "bank", bank)
    monkeypatch.setattr(type(setup), "preflight_database", lambda self: None)
    monkeypatch.setattr(gate, "daemon_setup", lambda args: setup)


@pytest.mark.parametrize("scratch", ["graph", "graph/scratch"])
def test_temporary_bank_files_are_not_embedding_inputs(tmp_path, monkeypatch, scratch):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": [], "two": []})
    stub_banks(tmp_path, monkeypatch, scratch=tmp_path / scratch)
    assert gate.main(args) == 0
    assert gate.main(args + ["--check"]) == 0
    artifact = json.loads((tmp_path / "mcp-contexts.json").read_bytes())
    assert set(artifact["daemon"]["embedding_files"]) == {"model"}


@pytest.mark.parametrize("scratch", ["graph", "graph/scratch", "separate"])
def test_simultaneous_captures_sharing_an_export(tmp_path, monkeypatch, scratch):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": []})
    parent = tmp_path / scratch
    stub_banks(tmp_path, monkeypatch, scratch=parent)
    # No capture should need to probe the default temporary directory.
    monkeypatch.setattr(tempfile, "tempdir", None)
    original = retained_daemon.DaemonSetup.bank
    barrier = Barrier(2, timeout=15)
    roots = []

    @contextmanager
    def synchronized(setup, config):
        roots.append(setup.scratch)
        barrier.wait()  # Both captures have recorded their inputs.
        with original(setup, config) as bank:
            barrier.wait()  # Both daemon logs exist for both startup scans.
            try:
                yield bank
            finally:
                barrier.wait()

    monkeypatch.setattr(retained_daemon.DaemonSetup, "bank", synchronized)
    runs = [[*args[:-1], str(tmp_path / name)] for name in ("first", "second")]
    with ThreadPoolExecutor(max_workers=2) as pool:
        assert list(pool.map(gate.main, runs)) == [0, 0]
    assert tempfile.tempdir is None
    assert len(set(roots)) == 2
    for root in roots:
        assert not root.exists() and not root.is_relative_to((tmp_path / "graph").resolve())
        if scratch == "separate":
            assert root.parent == parent.resolve()
    for run in runs:
        assert gate.main(run + ["--check"]) == 0


@pytest.mark.parametrize("name", ["TMPDIR", "TMP", "TEMP"])
@pytest.mark.parametrize("scratch", ["graph", "separate"])
def test_refuse_inherited_temp_in_export_before_launch(tmp_path, monkeypatch, capsys, name, scratch):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": []})
    launches = []
    stub_banks(tmp_path, monkeypatch, lambda: launches.append(True), tmp_path / scratch)
    graph = tmp_path / "graph"
    nested = graph if scratch == "graph" else graph / "temp"
    nested.mkdir(exist_ok=True)
    before = set(graph.rglob("*"))
    monkeypatch.setattr(tempfile, "tempdir", None)
    monkeypatch.setenv(name, str(nested))
    assert gate.main(args) == 2
    assert name in capsys.readouterr().err
    assert tempfile.tempdir is None and not launches
    assert set(graph.rglob("*")) == before
    assert not (tmp_path / "mcp-contexts.json").exists()
    monkeypatch.setenv(name, str(tmp_path))
    assert gate.main(args) == 0
    assert launches == [True]
    assert gate.main(args + ["--check"]) == 0


def test_recheck_temp_before_each_launch(tmp_path, monkeypatch):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": [], "two": []})
    launches = []

    def change_temp():
        launches.append(True)
        monkeypatch.setenv("TMPDIR", str(tmp_path / "graph"))

    stub_banks(tmp_path, monkeypatch, change_temp)
    assert gate.main(args) == 2
    assert launches == [True]
    assert not (tmp_path / "mcp-contexts.json").exists()
    assert not any((tmp_path / "scratch").iterdir())


@pytest.mark.parametrize("scratch", ["graph", "separate"])
def test_refuse_output_in_export_before_writing(tmp_path, monkeypatch, capsys, scratch):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": []})
    graph = tmp_path / "graph"
    stub_banks(tmp_path, monkeypatch, scratch=tmp_path / scratch)
    assert gate.main([*args[:-1], str(graph / "out")]) == 2
    assert "--out" in capsys.readouterr().err
    assert not (graph / "out").exists()
    assert gate.main(args) == 0
    assert gate.main(args + ["--check"]) == 0


@pytest.mark.parametrize("relative", ["sentence_bert_config.json", "mcp-gate-other/config.json"])
def test_startup_detects_transient_files_outside_the_owned_bank_root(tmp_path, monkeypatch, relative):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": []})
    graph = tmp_path / "graph"
    stub_banks(tmp_path, monkeypatch, scratch=graph)
    metadata = graph / relative
    metadata.parent.mkdir(exist_ok=True)
    before = set(graph.iterdir())
    original = retained_daemon.DaemonSetup.bank
    observed = []

    @contextmanager
    def during_refresh(setup, config):
        metadata.write_text('{"max_seq_length": 4}', encoding="utf-8")
        try:
            with original(setup, config) as bank:
                observed.append(json.loads(metadata.read_bytes())["max_seq_length"])
                yield bank
        finally:
            metadata.unlink()

    with monkeypatch.context() as patch:
        patch.setattr(retained_daemon.DaemonSetup, "bank", during_refresh)
        assert gate.main(args) == 2
    assert observed == [4]
    assert not (tmp_path / "mcp-contexts.json").exists()
    assert set(graph.iterdir()) == before
    assert gate.main(args) == 0
    assert gate.main(args + ["--check"]) == 0


@pytest.mark.parametrize("file", ["daemon", "ort", "graph/model", "graph/new-file"])
def test_changed_daemon_inputs_abort_before_publication(tmp_path, monkeypatch, file):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": [], "two": []})
    launches = []

    def rebuild():
        launches.append(True)
        if len(launches) == 2:
            (tmp_path / file).write_bytes(b"rebuilt")

    stub_banks(tmp_path, monkeypatch, rebuild)
    assert gate.main(args) == 2
    assert not (tmp_path / "mcp-contexts.json").exists()
    assert gate.main(args) == 0
    assert gate.main(args + ["--check"]) == 0


@pytest.mark.parametrize("field", ["revision", "binary_sha256", "embedding_files", "ort_sha256",
                                   "echo_confirmed"])
def test_check_needs_complete_provenance(tmp_path, monkeypatch, field):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": []})
    stub_banks(tmp_path, monkeypatch)
    assert gate.main(args) == 0
    path = tmp_path / "mcp-contexts.json"
    artifact = json.loads(path.read_bytes())
    del (artifact["rows"][0] if field == "echo_confirmed" else artifact["daemon"])[field]
    path.write_text(json.dumps(artifact), encoding="utf-8")
    assert gate.main(args + ["--check"]) == 2


def test_offline_parity_rejects_even_whitespace_drift(tmp_path, monkeypatch):
    from evals import regression_gate_mcp as gate

    args = inputs(tmp_path, monkeypatch, {"one": []})
    stub_banks(tmp_path, monkeypatch)
    assert gate.main(args) == 0
    path = tmp_path / "mcp-contexts.json"
    original = path.read_bytes()
    assert gate.main(args + ["--check"]) == 0
    assert gate.main(args) == 2
    assert path.read_bytes() == original
    artifact = json.loads(original)
    row, = artifact["rows"]
    assert row["context"] == json.dumps(EMPTY, indent=3)
    row["context"] += " "
    path.write_text(json.dumps(artifact), encoding="utf-8")
    assert gate.main(args + ["--check"]) == 2
    path.write_bytes(rest.BASELINE.read_bytes())
    assert gate.main(args + ["--check"]) == 2


def test_rest_gate_keeps_its_instrument_identity():
    assert rest.instrument_digests() == json.loads(rest.BASELINE.read_bytes())["manifest"]["instrument_sha256"]


def inputs(root, monkeypatch, cases):
    from evals import rebuild_contexts as rebuild

    questions = [{"question_id": key, "question": "river", "question_type": "knowledge-update",
                  "answer": "test", "question_date": "2026/01/02", "haystack_dates": ["2026/01/01"],
                  "haystack_sessions": [[{"role": "user", "content": text} for text in texts]]}
                 for key, texts in cases.items()]
    monkeypatch.setattr(rebuild, "pinned_rows", lambda: questions)
    cells = [{"question_id": q["question_id"], "question_sha256": rebuild.question_stamp(q),
              "source_sha256": "0" * 64, "slots": []} for q in questions]
    for cell in cells:
        if cell["question_id"] == "restatement":
            cell["slots"].append({"entity": "river", "attribute": "route", "kind": "scalar",
                                  "values": ["former route", cases["restatement"][0]]})
    data, fixture = root / "data.json", root / "fixture.json"
    data.write_text(json.dumps(questions), encoding="utf-8")
    fixture.write_text(json.dumps({"schema": rebuild.SCHEMA, "cells": cells}), encoding="utf-8")
    return ["--data", str(data), "--fixture", str(fixture), "--out", str(root)]


@pytest.mark.skipif(not os.environ.get("MCP_GATE_TEST_DAEMON"), reason="needs the local harness daemon")
def test_daemon_replies_and_interrupted_retry(tmp_path, monkeypatch):
    """Use a tiny ONNX graph, real disposable banks and the shipped /mcp handler."""
    from evals import regression_gate_mcp as gate
    from rust.daemon.harness import embedding_fixture, mcp_wire, pgdisposable
    import onnxruntime

    graph = tmp_path / "graph"
    embedding_fixture.create(graph, dimension=1024)
    capi = Path(onnxruntime.__file__).parent / "capi"
    library = next(p for p in capi.iterdir() if p.name == "onnxruntime.dll"
                   or p.name.startswith("libonnxruntime.so.")
                   or (p.name.endswith(".dylib") and p.name.startswith("libonnxruntime.")))
    prefix = "[2026/01/01] user: "
    intact = "水" * (1199 - len(prefix)) + "🐋"
    value = "the river ferry now follows the sheltered eastern channel"
    cases = {"cut": [intact + "x"], "intact": [intact], "empty": [], "low": ["memory cache"],
             "restatement": [value, "the river ferry was cancelled until further notice"],
             "superseded": [], "contested": []}
    args = inputs(tmp_path, monkeypatch, cases)
    scratch = graph / "scratch"
    roots = set()
    run = args + ["--daemon", os.environ["MCP_GATE_TEST_DAEMON"], "--daemon-revision", "a" * 40,
                  "--onnx-dir", str(graph), "--ort-library", str(library), "--scratch", str(scratch)]
    original_bank = retained_daemon.DaemonSetup.bank
    request = mcp_wire.request
    observed = []
    failure = "interrupt"

    def observe(port, method, body, headers, **kwargs):
        if not body or body.get("params", {}).get("name") != "memory_search":
            return request(port, method, body, headers, **kwargs)
        assert body["method"] == "tools/call"
        assert body["params"]["arguments"] == {
            "query": "river", "sources": ["bench"], "top_k": 6,
            "disable_recency_boost": True, "verbose": False, "explain": False}
        if failure == "verbose":
            body["params"]["arguments"]["verbose"] = True
        response = request(port, method, body, headers, **kwargs)
        if failure == "interrupt" and observed:
            raise KeyboardInterrupt
        if failure == "unavailable":
            raise ConnectionError("test disconnect")
        if failure != "verbose":
            event, = mcp_wire.sse_data(response)
            observed.append(json.loads(event)["result"]["content"][0]["text"].encode())
        return response

    @contextmanager
    def seeded(setup, config):
        roots.add(setup.scratch)
        case = list(cases)[len(observed)]
        if case == "low":
            config = {**config, "memory": {**config["memory"], "search_confidence_floor": 1.0}}
        if case == "contested":
            config = retained_daemon.bench_config()
            config["memory"]["cortex"]["protect_provenance"] = True
        with original_bank(setup, config) as bank:
            if case == "superseded":
                bank.store("river ferry at north pier")
                bank.tool("memory_supersede", old_text="river ferry at north pier",
                          new_text="river ferry at south pier")
            if case == "contested":
                bank.tool("memory_fact_set", entity="river", attribute="pier", value="north", origin="user")
                bank.tool("memory_fact_set", entity="river", attribute="pier", value="south")
            yield bank

    monkeypatch.setattr(mcp_wire, "request", observe)
    monkeypatch.setattr(retained_daemon.DaemonSetup, "bank", seeded)
    monkeypatch.setattr(retained_daemon.Bank, "get", lambda *a, **kw: pytest.fail("REST fallback"))
    path = tmp_path / "mcp-contexts.json"
    pg = pgdisposable.Slice("w0e")
    with pytest.raises(KeyboardInterrupt):
        gate.main(run)
    assert len(observed) == 1
    observed.clear()
    assert not path.exists() and not any(root.exists() for root in roots) and not pg.existing()
    for failure in ("unavailable", "verbose"):
        assert gate.main(run) == 2
        assert not path.exists() and not any(root.exists() for root in roots) and not pg.existing()
    failure = None
    assert gate.main(run) == 0
    assert not scratch.exists() and not any(root.exists() for root in roots) and not pg.existing()
    assert gate.main(args + ["--check"]) == 0
    rows = json.loads(path.read_bytes())["rows"]
    assert [row["context"].encode() for row in rows] == observed
    hits = {row["question_id"]: json.loads(row["context"]) for row in rows}
    cut, = hits["cut"]["entries"]
    assert cut["text"] == prefix + intact + "…" and cut["truncated"]
    full, = hits["intact"]["entries"]
    assert full["text"] == prefix + intact and "truncated" not in full
    assert hits["empty"] == EMPTY
    assert hits["low"]["entries"] and hits["low"]["low_confidence"]
    assert hits["restatement"]["cortex"][0]["value"] == value
    assert [e["text"] for e in hits["restatement"]["entries"]] == [prefix + cases["restatement"][1]]
    old = next(e for e in hits["superseded"]["entries"] if e.get("superseded"))
    assert old["replaced_by"]["preview"] == "river ferry at south pier"
    assert hits["contested"]["correction_note"] and hits["contested"]["cortex"][0]["correct_with"]
