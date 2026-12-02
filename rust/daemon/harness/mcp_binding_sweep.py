"""The MCP argument binder's sweep corpus and comparison helpers.

The sweep compared the Rust binder with the frozen Python server's binder in
process, case by case, and left with that server: ``main`` refuses. Its
corpus (``cases_for``: argument variants for every parameter of every tool in
the committed binding table, `src/mcp/binding.json`, plus unknown-name and
missing-parameter cases), its type-strict ``same`` and its ``MUTANTS`` list
stay for ``mcp_compare.py`` and ``test_mcp_binding.py``. The Rust binder's
own cases are unit tests in ``src/mcp/binding.rs``.

The corpus holds no naive `as_of` instant before 1970: on Windows, Python's
`timestamp()` raises OSError for one, where the Linux daemon converts it
(or, on 0001-01-01, refuses it: a unit test in `as_of.rs` covers that).
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path

TABLE = Path(__file__).resolve().parents[1] / "src/mcp/binding.json"

# Raw JSON number spellings: both parsers must read these bytes themselves.
NUMBERS = [
    "0", "1", "-1", "2", "3", "5", "7", "8", "9", "20", "50", "51", "120",
    "604800", "604801", "-0", "1.0", "1.5", "-0.0", "0.0", "0.5", "0.85",
    "1E2", "1e2", "0.1e1", "1e400", "-1e400", "1e-400", "1e19", "9.3e18",
    "-9.3e18", "9223372036854775807", "9223372036854775808",
    "123456789012345678901234567890", "1.0000000000000002", "4.5e15",
    "1" * 4300, "1" * 4301, "-" + "1" * 4299, "-" + "1" * 4300,
    "1" * 4300 + ".5", "1" * 4301 + ".5", "1" * 4300 + "e1", "[" + "1" * 4301 + "]",
]
STRINGS = [
    "", " ", "x", "probe", "5", "5.0", " 7 ", "+7", "-7", "007", "0_7", "1_000",
    "1__0", "0x10", "1e3", "5.5", "true", "True", "yes", "Y", "off", "on", "f",
    "2", "0", "1", "1.0", "0.0", "nan", "NaN", "inf", "-Infinity", "infinity",
    "1e400", "null", "Null", "[]", "[1,2]", '["a"]', '["a","b"]', "{}",
    '{"a":1}', '"q"', "[NaN]", "[Infinity]", "[1,]", " [1] ", "[[1]]",
    '[{"a":1}]', '{"a":1,"a":2}', "[1.5]", '["1"]', "[true]", "[null]",
    "　", " x", "\x1c", "\t\n", " probe ", " ",
    "expand", "collapse", "status", "EXPAND", "list", "update", "send",
    "user", "action", "agent", "+", "-", "auto", "directive", "constraint",
    "success", "memory", "evergreen", "volatile", "pull", "propose",
    "2026-10-01", "2026-10-01T12:00:00+00:00", "20261001", "2026-W40-4",
    "2026W404", "2026-W40", "2026W40", "2026-10-01 12:00", "2026-10-01T12",
    "2026-10-01T1230", "2026-10-01T12:30:45.5Z", "2026-10-01T12:30:45,1234567",
    "2026-10-01T12:30-05:30", "2026-10-01T12:30+0530", "2026-10-01x12:30",
    "yesterday", "2026-1001", "2026-13-01", "2026-02-30", "2024-02-29",
    "0000-01-01", "2026-10-01T", "2026-10-01T24:00", "2026-10-01T12:30Zx",
    "2026-10-01T12:30+24:00", "2026-10-01T12:30+23:59:59.999999",
    "2026-10-01T12:30+05:99", "2026-W54", "2020-W53-7", "2026-W53",
    "2026-10-01T12:3045", "2026-10-01T12:30:45.", "2026-10-01T12:30:45:67",
    "2026-10-01T123045678", "2026-10-01é12:00", "2026-10-01T12:00:00Z",
    "2026-10-01T12:00:00.000+00:00", "1696118400", " 1696118400.5 ",
    "2026-10-01T12:00:00 +00:00", "2026-10-1", "2026-W40-", "2026-W40-8",
    "2026-W40-0", "+2026-10-01", "2026-10-01T12:00:00+00", "2026-10-01T12:00:00-0000",
    "\U0001f600", "a\U0001f600b",
    "1" * 4301, "-" + "1" * 4300, " " + "1" * 4301, "1" * 4301 + ".0", "0" * 4301 + "1",
    "1" * 4300 + ".5", "+" + "1" * 4300, "1" * 4300, "-" + "1" * 4299 + "x",
    "[-" + "1" * 4300 + "]", "[" + "1" * 4301 + "]", "[" + "1" * 400 + "]",
    "0001-01-01T00:00:00+00:00", "9999-12-31T23:59:59+00:00", "0001-01-01T00:00:00+05:00",
]
COMPOUND = [
    "true", "false", "null", "[]", "{}", "[1]", "[1.5]", '["a"]', '["a","b"]',
    "[null]", "[true]", '["1"]', "[[1]]", "[{}]", '[{"a":1}]', '{"a":1}',
    '["a","a","a","a","a","a","a","a"]', '["a","a","a","a","a","a","a","a","a"]',
    "[1,2,3]", '[1,"x",null]', "[1.0]", '["2"]', "[9223372036854775808]",
    '{"b":1,"a":[1,2],"c":{"z":null,"y":1.5}}', '[{"b":1,"a":2},{"d":"x","c":true}]',
    "1" + "0" * 400, "-1" + "0" * 400,
]
MUTANTS = (
    "mcp-no-hint", "mcp-bind-no-preparse", "mcp-bind-text-preparse",
    "mcp-bind-strict-bool", "mcp-bind-length-bytes",
    "mcp-bind-no-default", "mcp-bind-loc-join", "mcp-bind-no-alias",
    "mcp-bind-int-no-string", "mcp-bind-float-int", "mcp-bind-ascii-strip",
    "mcp-bind-asof-lenient", "mcp-bind-asof-offset-range", "mcp-bind-no-infinity",
)
UNKNOWN_SETS = [
    {"limit": 3}, {"content": "x"}, {"note": "x"}, {"notes": "x"},
    {"text": "x"}, {"zzz": 1}, {"zzz": 1, "yyy": 2}, {"Query": "x"},
]


def baseline(node):
    kind = node["kind"]
    if kind == "str":
        return "probe" * max(1, node.get("min_length", 1))
    if kind == "literal":
        return node["expected"][0]
    if kind == "int":
        return max(node.get("ge", 1), node.get("gt", 0) + 1)
    if kind == "float":
        return 0.5
    if kind == "bool":
        return False
    if kind == "list":
        return []
    if kind == "dict":
        return {}
    if kind in ("nullable",):
        return None
    if kind == "union":
        return baseline(node["choices"][0]["node"])
    if kind == "after":
        return "probe" if node["validator"] == "_non_blank" else None
    return None


def lengths(node):
    """String lengths at each `max_length` / `min_length` edge in the node."""
    out = set()
    kind = node["kind"]
    if kind == "str":
        for key in ("max_length", "min_length"):
            if key in node:
                out |= {node[key] - 1, node[key], node[key] + 1}
    for child in ("inner", "items"):
        if child in node:
            out |= lengths(node[child])
    for choice in node.get("choices", []):
        out |= lengths(choice["node"])
    return {n for n in out if n >= 0}


def param_variants(param):
    raws = list(NUMBERS) + list(COMPOUND)
    raws += [json.dumps(s, ensure_ascii=False) for s in STRINGS]
    for n in sorted(lengths(param["schema"])):
        raws += [json.dumps("a" * n), json.dumps("\U0001f600" * n, ensure_ascii=False),
                 json.dumps(" " * n), json.dumps(["a" * n])]
    return raws


def cases_for(name, table):
    params = table["params"]
    required = {p["name"]: json.dumps(baseline(p["schema"]))
                for p in params if "default" not in p}

    def obj(fields):
        return "{" + ",".join(f"{json.dumps(k)}:{v}" for k, v in fields.items()) + "}"

    yield obj(required)
    yield "{}"
    for missing in required:
        yield obj({k: v for k, v in required.items() if k != missing})
    for p in params:
        for raw in param_variants(p):
            yield obj({**required, p["name"]: raw})
    accepted = [p["name"] for p in params]
    for extra in UNKNOWN_SETS:
        yield obj({**required, **{k: json.dumps(v) for k, v in extra.items()}})
        yield obj({k: json.dumps(v) for k, v in extra.items()})
    for a in accepted:
        if len(a) > 2:
            yield obj({**required, a[:-1]: '"x"'})
            yield obj({**required, a.upper(): '"x"'})


def same(a, b):
    """Type-strict equality: bool, int and float are distinct; floats by repr."""
    if type(a) is not type(b):
        return False
    if isinstance(a, float):
        return repr(a) == repr(b) or (math.isnan(a) and math.isnan(b))
    if isinstance(a, dict):
        return list(a) == list(b) and all(same(a[k], b[k]) for k in a)
    if isinstance(a, list):
        return len(a) == len(b) and all(same(x, y) for x, y in zip(a, b))
    return a == b


def main(argv=None):
    print("mcp_binding_sweep: the Python binder this sweep compared with left with the frozen "
          "package; the Rust binder's cases are unit tests in rust/daemon/src/mcp/binding.rs",
          file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
