"""Capture or check the compact MCP replies for the regression gate, without scoring."""
from __future__ import annotations

import argparse
from dataclasses import replace
import http.client
import json
import os
from pathlib import Path
import re
import sys
import tempfile

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from evals import longmemeval_bench as lme, rebuild_contexts, regression_gate
from evals.retained_artifacts import fingerprint, read_json, record
from evals.retained_daemon import (
    SOURCE, BenchError, add_daemon_arguments, bench_config, daemon_setup, report_incomplete,
)
from rust.daemon.harness import mcp_wire


POLICY = "rust-mcp-memory-search-ku78-v1"
OPTIONS = {"top_k": lme.ENTRY_WIDTH, "sources": [SOURCE], "disable_recency_boost": True,
           "verbose": False, "explain": False}


def reply_text(frame, request_id, query):
    """Validate the shipped tool envelope. Never reconstruct the text from structuredContent."""
    try:
        rpc = json.loads(frame)
        if (rpc["jsonrpc"] != "2.0" or "error" in rpc or type(rpc["id"]) is not int
                or rpc["id"] != request_id):
            raise ValueError
        result = rpc["result"]
        if result["isError"] is not False:
            raise BenchError("memory_search returned a tool error. Check the disposable daemon log.")
        block, = result["content"]
        text = block["text"]
        payload = json.loads(text)
        entries = payload["entries"]
        facts = payload["cortex"]
        if (block["type"] != "text" or payload != result["structuredContent"]
                or payload["query"] != query.strip() or "trace" in payload or "error" in payload
                or type(payload["low_confidence"]) is not bool
                or not isinstance(entries, list) or not isinstance(facts, list)
                or type(payload["count"]) is not int or payload["count"] != len(entries)):
            raise ValueError
        # A stored turn in these banks has a compact date. REST and verbose
        # hits carry the full timestamp and additional retrieval metadata.
        for entry in entries:
            if ("timestamp" in entry or not isinstance(entry["date"], str)
                    or not isinstance(entry["text"], str) or entry["source"] != SOURCE
                    or type(entry["id"]) is not int or type(entry["score"]) not in (int, float)):
                raise ValueError
        for fact in facts:
            if not all(isinstance(fact[key], str) for key in ("entity", "attribute", "value")):
                raise ValueError
        return text
    except (KeyError, TypeError, ValueError):
        raise BenchError("Invalid or non-compact memory_search reply. Check the daemon and retry.") from None


def search(session, query):
    try:
        response = session.tool("memory_search", {"query": query, **OPTIONS})
    except (OSError, http.client.HTTPException) as exc:
        raise BenchError(f"memory_search transport failed ({type(exc).__name__}). "
                         "Check the disposable daemon and retry.") from None
    if response["status"] != 200:
        raise BenchError(f"memory_search returned HTTP {response['status']}. Check the daemon and retry.")
    try:
        if (mcp_wire.header(response, "content-type") or "").startswith("text/event-stream"):
            frame, = mcp_wire.sse_data(response)
        else:
            frame = response["body"].decode("utf-8")
    except (KeyError, ValueError):
        raise BenchError("Invalid memory_search response frame. Check the daemon and retry.") from None
    return {"request_id": session.next_id, "frame": frame,
            "context": reply_text(frame, session.next_id, query)}


def input_stamps(setup):
    """Catch a rebuild between launches without hashing a large model for every question."""
    files = [setup.binary, setup.ort_library]
    files.extend(p for p in setup.onnx_dir.resolve().rglob("*") if p.is_file())
    stamps = {}
    for path in files:
        stat = path.stat()
        stamps[path] = (stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns)
    return stamps


def capture(questions, slots, setup, config, *, output):
    # Publication stages a file under output. Keep that and every bank
    # outside the export scanned by concurrent captures.
    export = setup.onnx_dir.resolve()
    output = output.resolve()
    if output.is_relative_to(export):
        raise BenchError("Set --out to a directory outside --onnx-dir.")
    scratch = setup.scratch.resolve()
    if scratch.is_relative_to(export):
        # Even gettempdir() can write a probe into the export on first use.
        scratch = output
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="mcp-gate-", dir=scratch) as root:
        return capture_in_root(questions, slots, replace(setup, scratch=Path(root)), config)


def capture_in_root(questions, slots, setup, config):
    export = setup.onnx_dir.resolve()
    stamps = input_stamps(setup)
    provenance = setup.provenance()
    changed = "Daemon or embedding inputs changed during capture. Retry with a stable build."
    rows = []
    for question in questions:
        qid = question["question_id"]
        if input_stamps(setup) != stamps:
            raise BenchError(changed)
        # The daemon inherits these independently of its disposable home.
        # Check the paths without probing or changing the process environment.
        for name in ("TMPDIR", "TMP", "TEMP"):
            directory = os.environ.get(name)
            if directory and Path(directory).resolve().is_relative_to(export):
                raise BenchError(f"Set {name} to a temporary directory outside --onnx-dir and retry.")
        with setup.bank(config) as bank:
            if input_stamps(setup) != stamps:
                raise BenchError(changed)
            for session in lme.chronological_turns(question):
                for turn in session:
                    bank.store(turn)
            echoes = regression_gate.replay_slots(bank, slots[qid], qid)
            reply = search(bank.session, question["question"])
        rows.append({"question_id": qid, "echo_confirmed": echoes, **reply})
        print(f"MCP context {len(rows)}/{len(questions)} captured: {qid}", flush=True)
    if input_stamps(setup) != stamps or setup.provenance() != provenance:
        raise BenchError(changed)
    return {"daemon": provenance, "rows": rows}


def valid_provenance(daemon):
    def digest(value, size=64):
        return (isinstance(value, str) and len(value) == size
                and re.fullmatch("[0-9a-f]+", value) is not None)

    if not isinstance(daemon, dict):
        return False
    files = daemon.get("embedding_files")
    return (daemon.get("engine") == "rust" and digest(daemon.get("revision"), 40)
            and digest(daemon.get("binary_sha256")) and digest(daemon.get("ort_sha256"))
            and isinstance(files, dict) and bool(files)
            and all(name and digest(value) for name, value in files.items()))


def check(artifact, manifest, questions):
    if artifact.get("manifest") != manifest or not valid_provenance(artifact.get("daemon", {})):
        raise BenchError("MCP capture inputs differ. Use the original inputs or a fresh output directory.")
    rows = artifact["rows"]
    if [row["question_id"] for row in rows] != manifest["question_ids"]:
        raise BenchError("MCP capture does not cover the ordered gate questions. Repeat the capture.")
    for row, question in zip(rows, questions, strict=True):
        echoes = row.get("echo_confirmed")
        if not isinstance(echoes, list) or any(
                not isinstance(echo, dict) or echo.get("question_id") != row["question_id"]
                or not all(isinstance(echo.get(key), str) and echo[key]
                           for key in ("entity", "attribute", "written", "kept")) for echo in echoes):
            raise BenchError(f"Incomplete confirmed writes for {row['question_id']}. Repeat the capture.")
        expected = reply_text(row["frame"], row["request_id"], question["question"])
        if row["context"].encode("utf-8") != expected.encode("utf-8"):
            raise BenchError(f"MCP context differs from the reply for {row['question_id']}. Repeat the capture.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--check", action="store_true", help="verify saved contexts offline")
    add_daemon_arguments(parser)
    args = parser.parse_args(argv)
    try:
        target = args.out / "mcp-contexts.json"
        if not args.check and target.exists():
            raise BenchError("MCP capture exists. Use --check or a new output directory.")
        pinned = rebuild_contexts.pinned_rows()
        fixture = read_json(args.fixture)
        slots = rebuild_contexts.fixture_cells(fixture, pinned)
        dataset_hash, data = lme.load_questions(args.data, ("knowledge-update",), None)
        by_id = {row["question_id"]: row for row in data}
        questions = []
        for row in pinned:
            question = by_id.get(row["question_id"])
            if not question or rebuild_contexts.question_stamp(question) != rebuild_contexts.question_stamp(row):
                raise BenchError("the oracle data does not match the pinned gate questions")
            questions.append(question)
        config = bench_config()
        instruments = regression_gate.instrument_digests()
        for path in (Path(__file__), Path(mcp_wire.__file__)):
            instruments[path.name] = fingerprint(path.read_text(encoding="utf-8"))
        manifest = {"policy": POLICY, "tool": "memory_search", "options": OPTIONS, "config": config,
                    "dataset_sha256": dataset_hash, "fixture_sha256": fingerprint(fixture),
                    "question_ids": list(slots), "protocol": mcp_wire.PROTOCOL,
                    "instrument_sha256": instruments}
        if not args.check:
            setup = daemon_setup(args)
            setup.preflight_database()
            artifact = {"manifest": manifest, **capture(questions, slots, setup, config, output=args.out)}
            check(artifact, manifest, questions)
            record(target, artifact)
        check(read_json(target), manifest, questions)
        print(f"Verified {len(questions)} MCP contexts against saved replies in {target}")
        return 0
    except (Exception, SystemExit) as exc:
        return report_incomplete("MCP gate capture", exc)


if __name__ == "__main__":
    raise SystemExit(main())
