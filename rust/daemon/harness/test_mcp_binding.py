"""The binding table and sweep: coverage and comparison strictness.

The table (``src/mcp/binding.json``) was generated from the frozen Python
MCP server by ``mcp_binding_table.py``; that generator and its currency and
Python-binding checks left with the Python oracle, so the committed table is
now the Rust daemon's own input.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import mcp_binding_sweep as sweep  # noqa: E402

BINDING_TABLE = HERE.parent / "src" / "mcp" / "binding.json"


def test_corpus_varies_every_parameter_of_every_tool():
    tables = json.loads(BINDING_TABLE.read_text(encoding="utf-8"))["tools"]
    for name, entry in tables.items():
        texts = [json.loads(t, parse_int=str) for t in sweep.cases_for(name, entry)]
        for param in entry["params"]:
            assert sum(param["name"] in t for t in texts) > 50, (name, param["name"])


def test_comparison_is_type_strict():
    assert not sweep.same(1, True)
    assert not sweep.same(1, 1.0)
    assert sweep.same(float("nan"), float("nan"))
    assert not sweep.same({"a": 1, "b": 2}, {"b": 2, "a": 1})
    assert sweep.same([1.5, "x"], [1.5, "x"])
