"""What counts as test code for CodeQL, in one place.

Two readers share this module:

* `ops/integrate.py merge`, which dismisses a batch's open code-scanning
  alerts as "used in tests" only when every one of them sits in test code
  (docs/dev/merge-batches.md, "CodeQL");
* `tests/test_codeql_test_code.py`, which keeps every glob of the shared
  definition matching only files that are compiled or run solely as tests
  (apart from two reviewed CI-tooling imports), and the CodeQL config's `paths-ignore` equal to the globs it honours.

The definition itself is data, `.github/codeql/test-only-paths.json`: each
glob, its language and why it matches only test code. A location is test
code when its file matches one of those globs, or when it is a Rust line
inside an item whose own outer attribute compiles it only for tests
(`#[cfg(test)]`, `#[cfg(all(test, ...))]`), found by lexing the file and
matching its braces. Every doubt falls towards "not test code": an
attribute this module cannot place on an item it recognises, a glob outside
the small grammar, or a file it cannot lex is never test code.

Standard library only. `integrate.py` loads this file from beside itself,
which is the batch checkout's copy; `merge` refuses to dismiss anything for
a batch that changes it (CODE_SCANNING_DECIDERS in `ops/integrate.py`).
"""

from __future__ import annotations

import json
import posixpath
import re
from dataclasses import dataclass

DEFINITION = ".github/codeql/test-only-paths.json"
CODEQL_CONFIG = ".github/codeql/codeql-config.yml"
LANGUAGES = ("python", "rust")


# --- the shared definition -------------------------------------------------

@dataclass(frozen=True)
class Glob:
    glob: str
    language: str
    why: str
    regex: re.Pattern


_SEGMENT = re.compile(r"[A-Za-z0-9_.*-]+")


def compile_glob(glob: str) -> re.Pattern:
    """The regex a glob of the definition's grammar matches, anchored to a
    repository-relative POSIX path: `*` matches within one path segment,
    a `**` segment at the start any leading directories, in the middle any
    directories between, and at the end everything below. Anything else
    (`?`, brackets, `**` inside a segment, a leading `/`, `.` or `..`
    segments, an empty segment) is refused, so this matcher and CodeQL's
    never read one glob two ways."""
    if not isinstance(glob, str) or not glob or glob.startswith("/") or glob.endswith("/"):
        raise ValueError(f"glob {glob!r}: not a relative path pattern")
    segments = glob.split("/")
    out = []
    for i, seg in enumerate(segments):
        last = i == len(segments) - 1
        if seg == "**":
            if len(segments) == 1:
                raise ValueError(f"glob {glob!r}: `**` alone matches everything")
            out.append(".+" if last else "(?:[^/]+/)*")
            continue
        if not _SEGMENT.fullmatch(seg) or "**" in seg or seg in (".", ".."):
            raise ValueError(f"glob {glob!r}: segment {seg!r} is outside the grammar "
                             "(letters, digits, `_`, `.`, `-` and `*` within a segment)")
        out.append("[^/]*".join(re.escape(part) for part in seg.split("*"))
                   + ("" if last else "/"))
    return re.compile("".join(out))


def load_definition(text: str) -> list[Glob]:
    """The globs of `.github/codeql/test-only-paths.json`; ValueError for
    anything but the documented shape."""
    raw = json.loads(text)
    if not isinstance(raw, dict) or raw.get("schema") != 1 or not isinstance(raw.get("globs"), list):
        raise ValueError(f"{DEFINITION}: expected schema 1 with a list of globs")
    globs = []
    for entry in raw["globs"]:
        if not isinstance(entry, dict) or set(entry) != {"glob", "language", "why"}:
            raise ValueError(f"{DEFINITION}: each glob has exactly glob, language and why")
        if entry["language"] not in LANGUAGES:
            raise ValueError(f"{DEFINITION}: {entry['glob']!r} has language "
                             f"{entry['language']!r}, not one of {LANGUAGES}")
        if not isinstance(entry["why"], str) or not entry["why"].strip():
            raise ValueError(f"{DEFINITION}: {entry['glob']!r} says no why")
        globs.append(Glob(entry["glob"], entry["language"], entry["why"],
                          compile_glob(entry["glob"])))
    if len({g.glob for g in globs}) != len(globs):
        raise ValueError(f"{DEFINITION}: a glob is listed twice")
    return globs


def matching_glob(globs: list[Glob], path: str) -> Glob | None:
    """The first glob matching this repository-relative POSIX path."""
    return next((g for g in globs if g.regex.fullmatch(path)), None)


# --- a Rust lexer, enough to match braces and read attributes ---------------

@dataclass(frozen=True)
class Token:
    kind: str       # "ident", "punct", "literal", "lifetime"
    text: str
    line: int       # 1-based line the token starts on
    end: int        # 1-based line it ends on


class LexError(ValueError):
    pass


_IDENT_START = re.compile(r"[A-Za-z_]|[^\x00-\x7f]")
_IDENT = re.compile(r"(?:[A-Za-z0-9_]|[^\x00-\x7f])*")
_NUMBER = re.compile(r"[0-9][0-9A-Za-z_]*(?:\.[0-9][0-9A-Za-z_]*)?")


def lex(text: str) -> list[Token]:
    """Rust tokens without whitespace or comments: line and nested block
    comments, strings and byte/C strings with escapes, raw strings with any
    number of `#`, character literals told apart from lifetimes. Raises
    LexError on an unterminated comment, string or character literal."""
    tokens: list[Token] = []
    i, line, n = 0, 1, len(text)

    def string_end(j: int) -> int:
        """Index just past the closing quote of a string opening at j."""
        k = j + 1
        while k < n:
            c = text[k]
            if c == "\\":
                k += 2
                continue
            if c == '"':
                return k + 1
            k += 1
        raise LexError(f"line {line}: unterminated string")

    def raw_end(j: int) -> int | None:
        """For `#...#"` at j (the hashes before the quote), the index just
        past the closing quote and hashes; None when it is not a raw string."""
        k = j
        while k < n and text[k] == "#":
            k += 1
        if k >= n or text[k] != '"':
            return None
        hashes = k - j
        close = '"' + "#" * hashes
        end = text.find(close, k + 1)
        if end < 0:
            raise LexError(f"line {line}: unterminated raw string")
        return end + len(close)

    def char_end(j: int) -> int | None:
        """For a `'` at j, the index past a character literal's closing
        quote, or None when it starts a lifetime or label."""
        if j + 1 < n and text[j + 1] == "\\":
            k = j + 2
            if k < n and text[k] == "u" and k + 1 < n and text[k + 1] == "{":
                k = text.find("}", k)
                if k < 0:
                    raise LexError(f"line {line}: unterminated character escape")
            k += 1
            if k < n and text[k] == "'":
                return k + 1
            # \x41 and the like: two more characters before the quote.
            close = text.find("'", j + 2)
            if close < 0 or "\n" in text[j:close]:
                raise LexError(f"line {line}: unterminated character literal")
            return close + 1
        if j + 2 < n and text[j + 2] == "'" and text[j + 1] != "\n":
            return j + 3
        return None

    def push(kind: str, start: int, end: int) -> None:
        nonlocal line
        chunk = text[start:end]
        tokens.append(Token(kind, chunk, line, line + chunk.count("\n")))
        line += chunk.count("\n")

    while i < n:
        c = text[i]
        if c == "\n":
            line += 1
            i += 1
        elif c in " \t\r\f\v":
            i += 1
        elif text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif text.startswith("/*", i):
            depth, j = 1, i + 2
            while depth:
                if j >= n:
                    raise LexError(f"line {line}: unterminated block comment")
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            line += text.count("\n", i, j)
            i = j
        elif c == '"':
            j = string_end(i)
            push("literal", i, j)
            i = j
        elif c == "'":
            j = char_end(i)
            if j is not None:
                push("literal", i, j)
                i = j
            else:
                m = _IDENT.match(text, i + 1)
                push("lifetime", i, m.end())
                i = m.end()
        elif _IDENT_START.match(c):
            m = _IDENT.match(text, i)
            word, j = m.group(), m.end()
            if word in ("r", "br", "cr") and j < n and text[j] in '#"':
                end = raw_end(j)
                if end is not None:
                    push("literal", i, end)
                    i = end
                    continue
                if word == "r" and text[j] == "#" and j + 1 < n and _IDENT_START.match(text[j + 1]):
                    m = _IDENT.match(text, j + 1)        # a raw identifier, r#type
                    push("ident", i, m.end())
                    i = m.end()
                    continue
            if word in ("b", "c") and j < n and text[j] == '"':
                end = string_end(j)
                push("literal", i, end)
                i = end
                continue
            if word == "b" and j < n and text[j] == "'":
                end = char_end(j)
                if end is None:
                    raise LexError(f"line {line}: malformed byte literal")
                push("literal", i, end)
                i = end
                continue
            push("ident", i, j)
            i = j
        elif c.isdigit():
            m = _NUMBER.match(text, i)
            push("literal", i, m.end())
            i = m.end()
        else:
            push("punct", i, i + 1)
            i += 1
    return tokens


_OPEN = {"(": ")", "[": "]", "{": "}"}
_CLOSE = {")", "]", "}"}


def _matching(tokens: list[Token], i: int) -> int | None:
    """Index of the bracket closing the one at i, or None when unbalanced."""
    stack = []
    for k in range(i, len(tokens)):
        t = tokens[k]
        if t.kind != "punct":
            continue
        if t.text in _OPEN:
            stack.append(_OPEN[t.text])
        elif t.text in _CLOSE:
            if not stack or stack.pop() != t.text:
                return None
            if not stack:
                return k
    return None


# --- attributes and the items they make test-only --------------------------

def _split_args(tokens: list[Token]) -> list[list[Token]] | None:
    """The comma-separated arguments of a bracket group's inside."""
    args, current, depth = [], [], 0
    for t in tokens:
        if t.kind == "punct" and t.text in _OPEN:
            depth += 1
        elif t.kind == "punct" and t.text in _CLOSE:
            depth -= 1
            if depth < 0:
                return None
        if depth == 0 and t.kind == "punct" and t.text == ",":
            args.append(current)
            current = []
        else:
            current.append(t)
    if depth:
        return None
    if current:
        args.append(current)
    return args


def _predicate_is_test(tokens: list[Token]) -> bool:
    """Is this cfg predicate true only in test builds: `test`, or
    `all(...)` with such a predicate among its arguments? `not(...)`,
    `any(...)` and everything else are not."""
    texts = [t.text for t in tokens]
    if texts == ["test"]:
        return True
    if len(texts) >= 3 and texts[0] == "all" and texts[1] == "(" and texts[-1] == ")" \
            and _matching(tokens, 1) == len(tokens) - 1:
        args = _split_args(tokens[2:-1])
        return bool(args) and any(_predicate_is_test(arg) for arg in args)
    return False


def attribute_is_test_only(inside: list[Token]) -> bool:
    """`inside` is an outer attribute's tokens between `#[` and `]`. True
    only for `cfg(<predicate>)` whose predicate holds only under test.
    `cfg_attr(...)` never counts: it adds attributes, it removes nothing."""
    texts = [t.text for t in inside]
    if len(texts) < 4 or texts[:2] != ["cfg", "("] or texts[-1] != ")":
        return False
    if _matching(inside, 1) != len(inside) - 1:
        return False
    args = _split_args(inside[2:-1])
    return args is not None and len(args) == 1 and _predicate_is_test(args[0])


# The items whose extent this module can find: everything up to a `;` at
# their own nesting level, or to the brace closing their first top-level
# `{`. Anything else an attribute can sit on (a field, an enum variant, a
# match arm, a statement, an expression, a macro call) is never test code.
ITEM_KEYWORDS = frozenset({"mod", "fn", "impl", "struct", "enum", "union", "trait",
                           "const", "static", "type", "use", "extern", "macro_rules"})
_QUALIFIERS = frozenset({"pub", "unsafe", "async", "default", "safe"})


@dataclass(frozen=True)
class Item:
    keyword: str
    name: str            # the identifier after the keyword, "" when none
    start: int           # line of its first outer attribute
    end: int             # line its `;` or closing `}` is on
    test_only: bool      # an outer attribute of its own compiles it only for tests
    attrs: tuple         # each outer attribute's inside tokens
    first: int           # index of its keyword token
    last: int            # index of its last token
    body: int | None     # index of its body's `{`, when it has one
    alone: bool = True   # no other code shares its first or last line


def _attribute_runs(tokens: list[Token]):
    """(index of the first `#`, list of insides, index after the run) for
    each run of consecutive outer attributes `#[...]`."""
    i, n = 0, len(tokens)
    while i < n:
        if not (tokens[i].text == "#" and i + 1 < n and tokens[i + 1].text == "["):
            i += 1
            continue
        start, attrs = i, []
        while i < n and tokens[i].text == "#" and i + 1 < n and tokens[i + 1].text == "[":
            close = _matching(tokens, i + 1)
            if close is None:
                return
            attrs.append(tokens[i + 2:close])
            i = close + 1
        yield start, attrs, i


def _item_at(tokens: list[Token], i: int) -> tuple[str, str, int, int, int | None, bool] | None:
    """(keyword, name, keyword index, last index, body index, stepped) of the
    item starting at token i (after its attributes), or None when no
    recognised item starts there. `stepped` says a `{` in the header was
    taken for part of it: that reading only ever lengthens the item, so an
    item read that way never counts as test code (fail closed)."""
    n = len(tokens)
    while i < n and tokens[i].kind == "ident" and (
            tokens[i].text in _QUALIFIERS
            or (tokens[i].text == "const" and i + 1 < n
                and tokens[i + 1].text in ("fn", "unsafe", "async", "extern"))
            or (tokens[i].text == "extern" and i + 1 < n and tokens[i + 1].kind == "literal")):
        if tokens[i].text == "extern":
            if i + 2 < n and tokens[i + 2].text == "{":
                break                # extern "C" { ... }: the keyword itself
            i += 2
            continue
        if tokens[i].text == "pub" and i + 1 < n and tokens[i + 1].text == "(":
            close = _matching(tokens, i + 1)
            if close is None:
                return None
            i = close + 1
            continue
        i += 1
    if i >= n or tokens[i].kind != "ident" or tokens[i].text not in ITEM_KEYWORDS:
        return None
    keyword, first = tokens[i].text, i
    name = ""
    after = i + (2 if keyword == "macro_rules" else 1)       # macro_rules ! name
    if after < n and tokens[after].kind == "ident":
        name = tokens[after].text
    depth = angle = 0
    stepped = False
    k = i + 1
    while k < n:
        t = tokens[k]
        k += 1
        if t.kind != "punct":
            continue
        if t.text == "<" and depth == 0:
            angle += 1
        elif t.text == ">" and depth == 0 and tokens[k - 2].text not in ("-", "="):
            angle = max(0, angle - 1)        # not the `>` of `->` or `=>`
        if t.text == "{" and depth == 0 and (
                (angle > 0 and tokens[k - 2].text in ("<", ","))
                or (keyword in ("const", "static") and tokens[k - 2].text == "=")):
            # A const-generic argument (`S<{ N }>`) or a const/static
            # initialiser block (`= { .. };`), not the body: step over it. A
            # `{` after a where clause's trailing comma is the body.
            close = _matching(tokens, k - 1)
            if close is None:
                return None
            k = close + 1
            stepped = True
            continue
        if t.text == "{" and depth == 0:
            close = _matching(tokens, k - 1)
            return None if close is None else (keyword, name, first, close, k - 1, stepped)
        if t.text in _OPEN:
            depth += 1
        elif t.text in _CLOSE:
            depth -= 1
            if depth < 0:
                return None          # the enclosing block closed first
        elif t.text == ";" and depth == 0:
            return keyword, name, first, k - 1, None, stepped
    return None


# Built-in attributes that change nothing about whether or what an item
# compiles to, so a test-only `cfg` after them still decides. Any other
# attribute before it (an attribute macro, `cfg_attr`) could rewrite the item
# before the `cfg` is read, and the item then never counts as test-only. A
# name counts only as itself (`#[inline]`, `#[allow(...)]`, `#[path = ...]`),
# never as the first segment of a macro's path (`#[inline::rewrite]`); the
# tool namespaces count with a following segment (`#[rustfmt::skip]`).
INERT_ATTRIBUTES = frozenset({"allow", "warn", "deny", "forbid", "expect", "doc", "cfg",
                              "path", "must_use", "inline", "cold"})
INERT_TOOLS = frozenset({"rustfmt", "clippy"})
# Built-in attributes that do not rewrite the item they sit on, so items
# inside it are read as written; any other attribute (an attribute macro) may
# re-emit its item's body, and nothing inside such an item counts as
# test-only. Prelude macros (`test`, `derive`, `bench`) are left out because
# an import can shadow them (`use tokio::test;`); built-in attributes cannot
# be shadowed.
_NOT_REWRITING = INERT_ATTRIBUTES | {"ignore", "should_panic", "repr", "non_exhaustive",
                                     "automatically_derived", "deprecated", "track_caller",
                                     "no_mangle", "used", "link", "export_name"}


def _attribute_name(attr) -> str | None:
    """A single-segment attribute's name (`inline` in `#[inline(always)]`),
    `tool::` for a known tool namespace, or None for a path (`a::b`)."""
    texts = [t.text for t in attr]
    if not texts or attr[0].kind != "ident":
        return None
    if texts[0] in INERT_TOOLS and texts[1:3] == [":", ":"] and len(attr) > 3 \
            and attr[3].kind == "ident":
        return texts[0] + "::"
    if len(texts) == 1 or texts[1] in ("(", "=", "["):
        return texts[0]
    return None


def _inert(attr) -> bool:
    name = _attribute_name(attr)
    return name is not None and (name in INERT_ATTRIBUTES or name.endswith("::"))


def _rewrites(attr) -> bool:
    name = _attribute_name(attr)
    return name is None or not (name in _NOT_REWRITING or name.endswith("::"))


def _macro_spans(tokens: list[Token]) -> list[tuple[int, int]]:
    """Token index ranges of every macro invocation's delimited input and
    every `macro_rules!` body: what a macro emits is not what its tokens
    read as, so an attribute inside one decides nothing."""
    spans = []
    for k in range(len(tokens) - 2):
        if tokens[k].kind != "ident" or tokens[k + 1].text != "!":
            continue
        open_ = k + 2
        if tokens[k].text == "macro_rules" and open_ < len(tokens) and tokens[open_].kind == "ident":
            open_ += 1
        if open_ < len(tokens) and tokens[open_].text in _OPEN:
            close = _matching(tokens, open_)
            spans.append((open_, len(tokens) if close is None else close))
    return spans


def _run_is_test_only(attrs: list[list[Token]]) -> bool:
    for attr in attrs:
        if attribute_is_test_only(attr):
            return True
        if not _inert(attr):
            return False
    return False


# What may come right before an item's attributes: the start of the file, the
# end of an earlier item or inner attribute, or the opening of a block. After
# anything else (`<`, `,`, `(`, `|`) the attribute sits on a generic or
# closure parameter, a field or an argument, never on an item.
_ITEM_BOUNDARY = frozenset({"{", "}", ";", "]"})


def items(tokens: list[Token]) -> list[Item]:
    """Every recognised item that carries outer attributes, at any depth
    outside macro input. An item counts as test-only when a test-only `cfg`
    comes before any attribute but the inert built-ins, no other code shares
    its first or last line, and no attribute macro on an enclosing item may
    re-emit it."""
    found = []
    macros = _macro_spans(tokens)
    n = len(tokens)
    for start, attrs, after in _attribute_runs(tokens):
        if any(a < start < b for a, b in macros):
            continue
        if start > 0 and tokens[start - 1].text not in _ITEM_BOUNDARY:
            continue
        item = _item_at(tokens, after)
        if item is None:
            continue
        keyword, name, first, last, body, stepped = item
        if last + 1 < n and tokens[last + 1].text == ";" and tokens[last].text == "}":
            last += 1                    # `use a::{b, c};`, `const S: T = T { .. };`
        alone = not stepped and ((start == 0 or tokens[start - 1].end < tokens[start].line)
                 and (last + 1 >= n or tokens[last + 1].line > tokens[last].end))
        found.append(Item(keyword, name, tokens[start].line, tokens[last].end,
                          _run_is_test_only(attrs), tuple(tuple(a) for a in attrs),
                          first, last, body, alone))
    rewriting = [(it.first, it.last) for it in found if any(_rewrites(a) for a in it.attrs)]
    return [it if not it.test_only or not any(a < it.first <= b for a, b in rewriting)
            else Item(it.keyword, it.name, it.start, it.end, False, it.attrs, it.first,
                      it.last, it.body, it.alone)
            for it in found]


def test_only_spans(text: str) -> list[tuple[int, int]]:
    """(first line, last line) of each item an outer attribute of its own
    compiles only for tests and that shares no line with other code (an alert
    names lines); [] for a file this lexer cannot read."""
    try:
        return [(it.start, it.end) for it in items(lex(text)) if it.test_only and it.alone]
    except LexError:
        return []


# --- a location's verdict ---------------------------------------------------

def test_code_reason(globs: list[Glob], path: str, start: int, end: int,
                     text: str | None) -> str | None:
    """Why lines start..end of `path` are test code, or None when they are
    not: the file matches a glob of the definition, or (Rust) both lines sit
    inside one item compiled only for tests. `text` is the file at the
    analysed commit (None when it does not exist there)."""
    glob = matching_glob(globs, path)
    if glob is not None:
        return f"test-only file ({glob.glob})"
    if text is None or not path.endswith(".rs") or start < 1 or end < start:
        return None
    for first, last in test_only_spans(text):
        if first <= start and end <= last:
            return f"inside a #[cfg(test)] item (lines {first}-{last})"
    return None


# --- what the guard needs ---------------------------------------------------

@dataclass(frozen=True)
class ModDecl:
    name: str
    path_attr: str | None     # the `#[path = "..."]` value, when given
    inline: tuple             # the directory segment of each inline module it sits
                              # in: its own `#[path]` when it has one, else its name
    test_only: bool           # it, or an inline module or item around it, is test-only
    line: int
    cfg_paths: tuple = ()     # paths a `#[cfg_attr(..., path = "...")]` may select
    inline_rooted: bool = False   # the outermost inline module has its own `#[path]`
    inline_cfg: bool = False      # an inline module around it picks a path by cfg_attr
    in_macro: bool = False        # it sits in macro input, which may or may not emit it


def _string_value(token: Token) -> str | None:
    text = token.text
    if token.kind != "literal" or not text.endswith('"'):
        return None
    if text.startswith('"'):
        return text[1:-1]
    m = re.fullmatch(r'r(#*)"(.*)"\1', text, re.S)
    return m.group(2) if m else None


def mod_declarations(text: str) -> list[ModDecl]:
    """Every out-of-line `mod name;` in a Rust file, with its `#[path]`, the
    inline modules around it, and whether it is compiled only for tests."""
    tokens = lex(text)
    attributed = {it.first: it for it in items(tokens)}
    spans = [(it.first, it.last) for it in attributed.values() if it.test_only]
    macros = _macro_spans(tokens)
    # (body open, body close, segment, from its own #[path], picks one by cfg_attr)
    inline_spans = []
    for k, t in enumerate(tokens):
        if t.kind == "ident" and t.text == "mod" and k + 2 < len(tokens) \
                and tokens[k + 1].kind == "ident" and tokens[k + 2].text == "{":
            close = _matching(tokens, k + 2)
            if close is not None:
                attrs = attributed[k].attrs if k in attributed else ()
                own = next((p for p in (_path_value(a) for a in attrs) if p is not None), None)
                by_cfg = any(a and a[0].text == "cfg_attr" and any(x.text == "path" for x in a)
                             for a in attrs)
                inline_spans.append((k + 2, close, own or tokens[k + 1].text.removeprefix("r#"),
                                     own is not None, by_cfg))
    decls = []
    for k, t in enumerate(tokens):
        if not (t.kind == "ident" and t.text == "mod" and k + 2 < len(tokens)
                and tokens[k + 1].kind == "ident" and tokens[k + 2].text == ";"):
            continue
        if k > 0 and tokens[k - 1].kind == "ident" and tokens[k - 1].text not in _QUALIFIERS:
            continue
        # Macro input: the macro may emit it, so it stays an edge (never made
        # test-only by an attribute inside the input, which items() skips).
        in_macro = any(a < k < b for a, b in macros)
        item = attributed.get(k)
        attrs = item.attrs if item else ()
        path_attr = next((p for p in (_path_value(a) for a in attrs) if p is not None), None)
        cfg_paths = tuple(_string_value(a[i + 2]) for a in attrs if a and a[0].text == "cfg_attr"
                          for i in range(len(a) - 2)
                          if a[i].text == "path" and a[i + 1].text == "="
                          and _string_value(a[i + 2]) is not None)
        around = [s for s in sorted(inline_spans) if s[0] < k < s[1]]
        test_only = any(first <= k <= last for first, last in spans)
        decls.append(ModDecl(tokens[k + 1].text.removeprefix("r#"), path_attr,
                             tuple(s[2] for s in around), test_only, t.line, cfg_paths,
                             bool(around) and around[0][3], any(s[4] for s in around),
                             in_macro))
    return decls


def _path_value(attr) -> str | None:
    """The value of a `#[path = "..."]` attribute's inside, else None."""
    if len(attr) == 3 and [x.text for x in attr[:2]] == ["path", "="]:
        return _string_value(attr[2])
    return None


def resolve_mod(file: str, decl: ModDecl, mod_rs: bool) -> list[str]:
    """Candidate repository paths of the file a `mod` declaration in `file`
    loads (Rust reference, "Module source filenames" and "path attribute").
    `mod_rs` says whether `file` is a mod-rs file (mod.rs or a crate root),
    whose children sit beside it rather than under its own name."""
    folder = posixpath.dirname(file)
    stem = posixpath.splitext(posixpath.basename(file))[0]
    # rustc joins an outermost inline module's own `#[path]` to the file's
    # folder even in a non-mod-rs file (checked with rustc, 7 December 2026).
    base = folder if mod_rs or decl.inline_rooted else posixpath.join(folder, stem)
    if decl.path_attr is not None:
        if not decl.inline:
            return [posixpath.normpath(posixpath.join(folder, decl.path_attr))]
        return [posixpath.normpath(posixpath.join(base, *decl.inline, decl.path_attr))]
    inner = posixpath.join(base, *decl.inline, decl.name)
    return [posixpath.normpath(inner + ".rs"), posixpath.normpath(posixpath.join(inner, "mod.rs"))]


def cfg_path_alternatives(file: str, decl: ModDecl, mod_rs: bool) -> list[str]:
    """The files a `#[cfg_attr(..., path = "...")]` on the declaration may
    load instead, resolved as a `#[path]` would be."""
    return [resolve_mod(file, ModDecl(decl.name, path, decl.inline, decl.test_only, decl.line,
                                      inline_rooted=decl.inline_rooted), mod_rs)[0]
            for path in decl.cfg_paths]


_INCLUDE = frozenset({"include", "include_str", "include_bytes"})


def includes(text: str) -> list[tuple[str, str | None, int, bool]]:
    """(macro, literal path, line, compiled only for tests) of each
    `include!`/`include_str!`/`include_bytes!` (or its raw `r#` name), with
    any of the three macro delimiters. The path is None when the argument is
    not one plain string literal (one with a backslash may hold an escape or
    a Windows separator this reader does not resolve), so the caller cannot
    follow it; an argument built on `env!("OUT_DIR")` names build output,
    never a tracked file, and is left out. Calls this reader cannot see by
    name are `hidden_includes`."""
    tokens = lex(text)
    spans = [(it.first, it.last) for it in items(tokens) if it.test_only]
    found = []
    for k, t in enumerate(tokens[:-3]):
        name = t.text.removeprefix("r#")
        if t.kind == "ident" and name in _INCLUDE and tokens[k + 1].text == "!" \
                and tokens[k + 2].text in _OPEN:
            close = _matching(tokens, k + 2)
            inside = tokens[k + 3:close] if close is not None else []
            if len(inside) == 2 and inside[1].text == ",":
                inside = inside[:1]          # a trailing comma after the one argument
            if len(inside) == 1 and _plain_path(inside[0]) is not None:
                value = _plain_path(inside[0])
            elif _out_dir_concat(inside):
                continue
            else:
                value = None
            found.append((name, value, t.line, any(a <= k <= b for a, b in spans)))
    return found


def hidden_includes(text: str) -> list[tuple[int, str]]:
    """(line, what) of each way a file may call an include macro under a
    name `includes` does not read: a `use` that renames one (`use
    std::include as inc;`), and a macro call named by a metavariable
    (`$m!(...)` in a macro_rules body)."""
    tokens = lex(text)
    found = []
    k = 0
    while k < len(tokens):
        t = tokens[k]
        # A use declaration; `impl Trait + use<'a>` (precise capturing) is not one.
        if t.kind == "ident" and t.text == "use" and not (k and tokens[k - 1].text in ("+", "impl")):
            depth, j = 0, k + 1
            while j < len(tokens) and not (depth == 0 and tokens[j].text == ";"):
                depth += {"{": 1, "}": -1}.get(tokens[j].text, 0)
                if tokens[j].kind == "ident" and tokens[j].text.removeprefix("r#") in _INCLUDE \
                        and j + 1 < len(tokens) and tokens[j + 1].text == "as":
                    found.append((tokens[j].line, f"{tokens[j].text.removeprefix('r#')} "
                                                  "renamed by `use ... as`"))
                j += 1
            k = j
        elif t.text == "$" and k + 3 < len(tokens) and tokens[k + 1].kind == "ident" \
                and tokens[k + 2].text == "!" and tokens[k + 3].text in _OPEN:
            found.append((t.line, f"${tokens[k + 1].text}! (a macro call named by a "
                                  "metavariable)"))
        k += 1
    return found


def _plain_path(token: Token) -> str | None:
    """A string literal's value when it holds no backslash, else None."""
    value = _string_value(token)
    return None if value is None or "\\" in value else value


def _out_dir_concat(inside: list[Token]) -> bool:
    """`concat!(env!("OUT_DIR"), "<literal>", ...)`: a path into cargo's
    build output for this crate, whose literals hold no backslash and,
    joined, no `..` segment that could climb back into the tree."""
    texts = [x.text for x in inside]
    if texts[:7] != ["concat", "!", "(", "env", "!", "(", '"OUT_DIR"'] or texts[7:8] != [")"]:
        return False
    rest = inside[8:]
    if not rest or rest[-1].text != ")":
        return False
    args = rest[:-1]
    # `, "lit"` pairs, with an optional trailing comma.
    values = []
    while args:
        if args[0].text != ",":
            return False
        if len(args) > 1:
            value = _plain_path(args[1])
            if value is None:
                return False
            values.append(value)
        args = args[2:]
    # concat! joins its literals, so `"/."` then `"./"` still spells `/../`.
    return ".." not in "".join(values).split("/")


def metavariable_mods(text: str) -> list[int]:
    """Lines of each `mod $name;` (a macro builds the module's name, so no
    file can be found for it)."""
    tokens = lex(text)
    return [t.line for k, t in enumerate(tokens[:-1])
            if t.kind == "ident" and t.text == "mod" and tokens[k + 1].text == "$"]
