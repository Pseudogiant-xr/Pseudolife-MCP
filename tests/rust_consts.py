"""Read string constants out of the Rust daemon's source, for tests that pin
Python-side copies (eval harnesses, the extractor shim) to what the daemon
actually sends. The daemon's source is the surviving source of truth for
these strings, so a test compares against it instead of a Python twin.

Only the forms the daemon uses are understood: ``pub const NAME: &str =
"...";``, ``pub const NAME: &str = concat!("...", "...",);`` made of plain
string literals with the escapes Rust allows in them, ``include_str!("file")``
and plain integer constants. Anything else raises,
so a refactor of the constant fails the test that reads it instead of
silently matching less. Callers name the Rust file with a literal
``/ "rust" /`` path, so tests/test_suite_classes.py sees that they read
rust/ files and keeps them in CI's lane for Rust-only changes.
"""
from __future__ import annotations

from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]

_LITERAL = re.compile(r'"((?:[^"\\]|\\.)*)"', re.S)
_ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", '"': '"', "'": "'"}


def _unescape(body: str) -> str:
    out, i = [], 0
    while i < len(body):
        ch = body[i]
        if ch != "\\":
            out.append(ch)
            i += 1
            continue
        nxt = body[i + 1]
        if nxt in _ESCAPES:
            out.append(_ESCAPES[nxt])
            i += 2
        elif nxt == "u":
            close = body.index("}", i)
            out.append(chr(int(body[i + 3:close], 16)))
            i = close + 1
        elif nxt == "x":
            out.append(chr(int(body[i + 2:i + 4], 16)))
            i += 4
        elif nxt == "\n":
            # A line-continuation escape skips the newline and leading spaces.
            i += 2
            while i < len(body) and body[i] in " \t\n\r":
                i += 1
        else:
            raise ValueError(f"unsupported Rust escape \\{nxt}")
    return "".join(out)


def str_const(name: str, path: Path) -> str:
    """The value of the Rust ``&str`` constant ``name`` declared in ``path``."""
    source = path.read_text(encoding="utf-8")
    match = re.search(
        rf"^(?:pub(?:\([^)]*\))? )?const {re.escape(name)}: &str = (.*?);\s*$",
        source, re.M | re.S)
    if not match:
        raise LookupError(f"no `const {name}: &str` in {path.relative_to(ROOT)}")
    expr = match.group(1).strip()
    included = re.fullmatch(r'include_str!\("([^"\\]+)"\)', expr)
    if included:
        return (path.parent / included.group(1)).read_text(encoding="utf-8")
    if expr.startswith("concat!(") and expr.endswith(")"):
        inner = expr[len("concat!("):-1]
    elif expr.startswith('"'):
        inner = expr
    else:
        raise ValueError(f"{name} is not a string literal or concat! of literals")
    literals = list(_LITERAL.finditer(inner))
    leftover = _LITERAL.sub("", inner)
    leftover = re.sub(r"//[^\n]*", "", leftover)
    if not literals or leftover.replace(",", "").strip():
        raise ValueError(f"{name} holds something other than string literals: "
                         f"{leftover.strip()[:80]!r}")
    return "".join(_unescape(m.group(1)) for m in literals)


def int_const(name: str, path: Path) -> int:
    """The value of the Rust integer constant ``name`` declared in ``path``:
    an integer literal, or a product of them (``7 * 86400``)."""
    source = path.read_text(encoding="utf-8")
    match = re.search(
        rf"^\s*(?:pub(?:\([^)]*\))? )?const {re.escape(name)}: [ui](?:size|8|16|32|64) = "
        r"([0-9_]+(?:\s*\*\s*[0-9_]+)*);", source, re.M)
    if not match:
        raise LookupError(f"no integer `const {name}` in {path.relative_to(ROOT)}")
    value = 1
    for factor in match.group(1).split("*"):
        value *= int(factor.strip().replace("_", ""))
    return value
