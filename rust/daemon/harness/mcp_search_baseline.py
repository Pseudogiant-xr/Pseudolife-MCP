"""Compare explain=false response bytes against an unmodified daemon binary.

Both daemons hydrate independent copies of the same offline fixture bank.
The comparison retains the entire SSE body, including both MCP payload
representations, and the HTTP status. Session header values are transport
identifiers and do not appear in the body. The bank holds no facts, so a
change to the facts a search serves does not show here.
"""

import argparse
import json
from pathlib import Path

import run as harness
from mcp_wire import Session, sse_data


class PlainSearch(harness.SCENARIOS["mcp-search-explain"]):
    name = "mcp-search-baseline"

    def prepare_template(self, dsn):
        import psycopg

        super().prepare_template(dsn)
        # Both arms must inherit one identity. Independent first starts
        # otherwise append different UUIDs and audit hashes to the bank.
        with psycopg.connect(dsn) as conn:
            harness.assert_disposable(conn)
            conn.execute("INSERT INTO meta (key, value) VALUES "
                         "('coordination_bank_id', to_jsonb(%s::text))",
                         ("00000000-0000-4000-8000-000000000001",))

    def timeline(self, procs, holders):
        sessions = {side: Session(proc.port, harness.T_DEFAULT) for side, proc in procs.items()}
        self.replies = {side: [] for side in sessions}
        try:
            for args in ({"query": "memory"}, {"query": "memory", "verbose": True},
                         {"query": "memory", "explain": False, "min_score": 0.9},
                         {"query": "   ", "explain": False}):
                answers = {}
                for side, session in sessions.items():
                    response = session.tool("memory_search", args)
                    if args["query"].strip():
                        result = json.loads(sse_data(response)[0])["result"]
                        self.replies[side].append(result["structuredContent"]["entries"])
                    answers[side] = {"status": response["status"], "headers": {},
                                     "bytes": response["body"].decode("utf-8")}
                c = harness.case(json.dumps(args), "POST", "/mcp")
                c["_answers"] = (answers["python"], answers["rust"])
                yield c
        finally:
            for session in sessions.values():
                session.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-bin", required=True, type=Path)
    parser.add_argument("--rust-bin", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    baseline = args.baseline_bin.resolve()
    original = harness.daemons.python_daemon
    # Use the runner's first arm for the baseline binary; Python still
    # seeds the bank but does not supply these response expectations.
    harness.daemons.python_daemon = lambda home, port, env: harness.daemons.rust_daemon(
        baseline, home, port, harness.rust_env(env))
    try:
        result = harness.run_scenario(PlainSearch(), args.rust_bin.resolve(),
                                      harness.daemons.scratch_root(), "live")
    finally:
        harness.daemons.python_daemon = original
    result["reference"] = "baseline Rust binary"
    args.out.write_text(json.dumps(result, indent=1), encoding="utf-8")
    bad = sum(bool(c["diffs"]) for c in result["cases"])
    print(f"baseline comparison: {len(result['cases'])} cases, {bad} response diffs, "
          f"{len(result['db_diffs'])} bank diffs", flush=True)
    return int(bool(bad or result["db_diffs"]))


if __name__ == "__main__":
    raise SystemExit(main())
