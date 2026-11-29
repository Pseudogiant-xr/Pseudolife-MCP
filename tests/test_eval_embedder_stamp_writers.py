"""Every eval harness that builds an embedder stamps it into what it writes.

A static guard over ``evals/``: any entry point that constructs an
embedder, directly or through a helper that returns one, must call
``embedder_stamp``. The helper itself is tested in
``test_eval_embedder_stamp.py``. The behavioural tests of the LongMemEval,
BEAM and rebuild writers, and the ``build_service`` factory routes the
guard used to pin, were deleted with the frozen Python evals they tested.
"""
from __future__ import annotations

import ast
from pathlib import Path

EVALS = Path(__file__).resolve().parents[1] / "evals"
# Calls that construct an embedder in-process. Reached directly or through
# any evals function that (transitively) makes one, e.g. build_service.
_CONSTRUCTORS = {"EmbeddingPipeline", "MemoryService", "SentenceTransformer"}
_STAMP_MODULE = "embedder_stamp"
# The helpers that WRITE a stamp (or carry one onto a derived dict).
_WRITERS = {"describe", "describe_model", "stamp_row", "record_stage",
            "carry"}


def _eval_modules() -> dict[str, ast.Module]:
    skip = {"results", "data", "models", "prompts"}
    out = {}
    for path in sorted(EVALS.rglob("*.py")):
        rel = path.relative_to(EVALS)
        if skip & set(rel.parts[:-1]) or path.stem == _STAMP_MODULE:
            continue
        out[path.stem] = ast.parse(path.read_text(encoding="utf-8"),
                                   filename=str(path))
    return out


def _module_name(name: str | None) -> str | None:
    if not name:
        return None
    parts = name.split(".")
    return parts[-1] if parts[0] == "evals" or len(parts) == 1 else None


class _Calls(ast.NodeVisitor):
    """Per function (and ``<module>`` for top-level code): the calls made,
    the names bound to a call's result, and what is returned, plus the
    module's import aliases. Functions are keyed by bare name, so two
    same-named defs merge — conservative for a guard."""

    def __init__(self):
        self.stack = ["<module>"]
        self.calls: dict[str, list[ast.expr]] = {"<module>": []}
        self.assigns: dict[str, dict[str, list[ast.expr]]] = {"<module>": {}}
        self.returns: dict[str, list[ast.expr]] = {"<module>": []}
        self.aliases: dict[str, str] = {}               # alias -> module
        self.names: dict[str, tuple[str, str]] = {}     # name -> (mod, attr)

    def _enter(self, node):
        self.calls.setdefault(node.name, [])
        self.assigns.setdefault(node.name, {})
        self.returns.setdefault(node.name, [])
        self.stack.append(node.name)
        self.generic_visit(node)
        self.stack.pop()

    visit_FunctionDef = visit_AsyncFunctionDef = _enter

    def visit_Import(self, node):
        for a in node.names:
            mod = _module_name(a.name)
            if mod:
                self.aliases[a.asname or mod] = mod

    def visit_ImportFrom(self, node):
        mod = _module_name(node.module)
        for a in node.names:
            if mod:
                self.names[a.asname or a.name] = (mod, a.name)
            if a.name in _CONSTRUCTORS:
                self.names[a.asname or a.name] = ("<ctor>", a.name)

    def visit_Assign(self, node):
        if isinstance(node.value, ast.Call):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    self.assigns[self.stack[-1]].setdefault(
                        target.id, []).append(node.value.func)
        self.generic_visit(node)

    def visit_Return(self, node):
        if node.value is not None:
            self.returns[self.stack[-1]].append(node.value)
        self.generic_visit(node)

    def visit_Call(self, node):
        self.calls[self.stack[-1]].append(node.func)
        self.generic_visit(node)


def _resolve(func: ast.expr, mod: str, info: _Calls,
             defined: set[str]) -> tuple[str, str] | None:
    if isinstance(func, ast.Name):
        if func.id in info.names:
            return info.names[func.id]
        if func.id in _CONSTRUCTORS:
            return ("<ctor>", func.id)
        if func.id in defined:
            return (mod, func.id)
        return None
    if isinstance(func, ast.Attribute):
        if func.attr in _CONSTRUCTORS:
            return ("<ctor>", func.attr)
        if isinstance(func.value, ast.Name) and func.value.id in info.aliases:
            return (info.aliases[func.value.id], func.attr)
    return None


def _analyse() -> dict:
    """The construction map of evals/.

    * ``factories`` — functions that RETURN what a constructor or another
      factory built (the build_service helpers); they hand the embedder on
      and stamp nothing themselves.
    * ``sites`` — every other function that calls a constructor or a
      factory: the place the embedder is used, so the place it is stamped.
    * ``constructs`` — modules reaching a constructor through any chain of
      calls (warm_cache_probe -> ls.run_rung -> build_service).
    * ``writes`` — functions calling a stamp-WRITING helper; merge_rows,
      labels and the warning helpers read stamps and do not count.
    """
    modules = _eval_modules()
    infos, edges = {}, {}
    for mod, tree in modules.items():
        info = _Calls()
        info.visit(tree)
        infos[mod] = info
        defined = set(info.calls) - {"<module>"}
        for fn, funcs in info.calls.items():
            edges[(mod, fn)] = {t for f in funcs
                                if (t := _resolve(f, mod, info, defined))}

    factories: set[tuple[str, str]] = set()

    def builds(target) -> bool:
        return target[0] == "<ctor>" or target in factories

    changed = True
    while changed:
        changed = False
        for mod, info in infos.items():
            defined = set(info.calls) - {"<module>"}
            for fn, returned in info.returns.items():
                if (mod, fn) in factories:
                    continue
                for value in returned:
                    funcs = ([value.func] if isinstance(value, ast.Call)
                             else info.assigns[fn].get(value.id, [])
                             if isinstance(value, ast.Name) else [])
                    if any((t := _resolve(f, mod, info, defined))
                           and builds(t) for f in funcs):
                        factories.add((mod, fn))
                        changed = True
                        break

    building = {node for node, targets in edges.items()
                if any(t[0] == "<ctor>" for t in targets)}
    changed = True
    while changed:
        changed = False
        for node, targets in edges.items():
            if node not in building and targets & building:
                building.add(node)
                changed = True
    writes = {node for node, targets in edges.items()
              if any(t[0] == _STAMP_MODULE and t[1] in _WRITERS
                     for t in targets)}
    sites = {node for node, targets in edges.items()
             if node not in factories and any(builds(t) for t in targets)}
    return {"factories": factories, "sites": sites, "writes": writes,
            "constructs": {mod for mod, _ in building},
            "stamps": {mod for mod, _ in writes}}


def test_the_guard_sees_every_known_construction_path():
    """A guard that silently flags nothing passes everything. Pin the
    retained modules that construct an embedder in-process, and the
    row readers that must not be flagged."""
    found = _analyse()
    assert {"embedder_recall", "embedder_cpu_probe"} <= found["constructs"]
    # the ones that only read rows back are not flagged
    assert not {"replicate", "leak_check", "lme_rejudge", "context_format",
                } & found["constructs"]
    assert {("embedder_recall", "main"), ("embedder_cpu_probe", "main")
            } <= found["sites"]


def test_every_construction_site_writes_the_stamp():
    """Where an embedder is used, it is stamped: every function that calls
    a constructor or a build_service-style factory must call a stamp-writing
    helper itself. A module-wide check would let report()'s merge_rows
    stand in for a deleted row stamp in the run loop (2026-09-23 review)."""
    found = _analyse()
    missing = sorted(found["sites"] - found["writes"])
    assert not missing, (
        f"these functions build or use an embedder but write no stamp: "
        f"{missing}")


def test_every_eval_that_builds_an_embedder_stamps_it():
    """cpu_dtype "auto" is bf16 on a native-bf16 CPU and fp32 elsewhere,
    so an unstamped result file cannot say which precision produced it.
    Any evals module that reaches a constructor — also through a runner
    that stamps its own result, which the caller can still drop (as
    warm_cache_probe's field-picking did) — must call a stamp-writing
    helper (into its result file; stdout for the two stdout-only probes)."""
    found = _analyse()
    missing = sorted(found["constructs"] - found["stamps"])
    assert not missing, (
        f"these evals build an embedder but write no stamp: {missing}")
