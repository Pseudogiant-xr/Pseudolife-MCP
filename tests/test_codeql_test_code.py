"""What counts as test code for CodeQL (ops/codeql_test_code.py).

Two kinds of test here:

* the guard: every glob of `.github/codeql/test-only-paths.json` matches
  only files compiled or run solely as tests (apart from the reviewed CI
  tooling imports in CI_TOOLING_IMPORTS), checked over the whole
  tracked tree, so a production file that later takes a test-looking name
  fails here before CodeQL stops reading it or `integrate.py merge`
  dismisses an alert in it; and the CodeQL config ignores exactly the
  globs of the languages whose analysis honours `paths-ignore`. Beside it,
  every file ops/codeql_depinfo.py lets a shipped program read from a folder
  of test data is one that shipped code still reads;
* the reader: the lexer and the `#[cfg(test)]` span finder, with the near
  misses that must never count as test code.
"""

from __future__ import annotations

import ast
import importlib.util
import posixpath
import re
import subprocess
import sys
import tomllib
from functools import lru_cache
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]


def _load():
    spec = importlib.util.spec_from_file_location(
        "codeql_test_code_under_test", ROOT / "ops" / "codeql_test_code.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


code = _load()

# The languages whose CodeQL analysis honours `paths-ignore` under
# `build-mode: none`, measured on this branch's own analysis against
# master's (the pull request that added this file records the runs).
HONOURED = ("python", "rust")


@lru_cache(maxsize=1)
def _tracked() -> tuple[str, ...]:
    out = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, capture_output=True,
                         check=True).stdout.decode("utf-8")
    return tuple(p for p in out.split("\0") if p and (ROOT / p).is_file())


def _text(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


@lru_cache(maxsize=1)
def _globs():
    return code.load_definition(_text(code.DEFINITION))


# --- the guard over the tree ---------------------------------------------------

def test_the_codeql_config_ignores_exactly_the_honoured_globs():
    config = yaml.safe_load(_text(code.CODEQL_CONFIG))
    assert set(config) == {"paths-ignore"}, "the config holds paths-ignore and nothing else"
    assert config["paths-ignore"] == [g.glob for g in _globs() if g.language in HONOURED]


def test_the_workflow_reads_the_config():
    workflow = yaml.safe_load(_text(".github/workflows/codeql.yml"))
    init = next(s for s in workflow["jobs"]["analyze"]["steps"]
                if s.get("uses", "").startswith("github/codeql-action/init"))
    assert init["with"]["config-file"] == "./" + code.CODEQL_CONFIG


# Every extension a CodeQL analysis of this repository reads (actions,
# javascript-typescript, python, rust), plus the other languages CodeQL
# knows, so a glob never quietly covers another language's code.
CODE_SUFFIXES = (".rs", ".py", ".js", ".mjs", ".cjs", ".jsx", ".ts", ".mts", ".cts", ".tsx",
                 ".html", ".htm", ".vue", ".yml", ".yaml", ".go", ".java", ".kt", ".cs",
                 ".rb", ".swift", ".c", ".h", ".cc", ".cpp", ".hpp")


def test_every_glob_matches_something_and_only_its_language():
    for glob in _globs():
        matched = [p for p in _tracked() if glob.regex.fullmatch(p)]
        assert matched, f"{glob.glob} matches no tracked file"
        stray = _strays(glob, matched)
        assert not stray, f"{glob.glob} ({glob.language}) also matches {stray[:5]}"


def _strays(glob, paths: list[str]) -> list[str]:
    """The code files among `paths` written in a language other than the glob's."""
    suffix = {"rust": (".rs",), "python": (".py",)}[glob.language]
    return [p for p in paths if p.endswith(CODE_SUFFIXES) and not p.endswith(suffix)]


_UNRESOLVED: set[str] = set()


@lru_cache(maxsize=1)
def _rust_reach() -> dict[str, set[bool]]:
    """Every Rust file each crate compiles, with the contexts it is reached
    in: True when only a test build compiles it (an integration test target,
    or a `mod` declared under #[cfg(test)] or inside a module that is)."""
    tracked = set(_tracked())
    reach: dict[str, set[bool]] = {}
    queue: list[tuple[str, bool, bool]] = []      # (file, test-only, mod-rs)

    def root(path: str, test: bool) -> None:
        path = posixpath.normpath(path)
        if path in tracked:
            queue.append((path, test, True))

    for manifest in (p for p in tracked if p.endswith("Cargo.toml") and p.startswith("rust/")):
        crate = posixpath.dirname(manifest)
        data = tomllib.loads(_text(manifest))
        if "package" not in data:
            continue
        package = data["package"]
        targets = {"lib": [data["lib"]] if "lib" in data else [],
                   "bin": data.get("bin", []), "test": data.get("test", []),
                   "bench": data.get("bench", []), "example": data.get("example", [])}
        for kind, entries in targets.items():
            for entry in entries:
                if "path" in entry:
                    root(posixpath.join(crate, entry["path"]), kind == "test")
        if not any("path" in e for e in targets["lib"]):
            root(posixpath.join(crate, "src/lib.rs"), False)
        root(posixpath.join(crate, "src/main.rs"), False)
        build = package.get("build", "build.rs")
        if isinstance(build, str):
            root(posixpath.join(crate, build), False)
        for path in tracked:
            folder = posixpath.dirname(path)
            if not path.endswith(".rs"):
                continue
            if folder == posixpath.join(crate, "src/bin") and package.get("autobins", True):
                root(path, False)
            if folder == posixpath.join(crate, "tests") and package.get("autotests", True):
                root(path, True)
            for kind in ("benches", "examples"):
                if folder == posixpath.join(crate, kind):
                    root(path, False)

    seen = set()
    while queue:
        path, test, mod_rs = queue.pop()
        reach.setdefault(path, set()).add(test)
        if (path, test, mod_rs) in seen:
            continue
        seen.add((path, test, mod_rs))
        queue += _file_edges(path, _text(path), tracked, test, mod_rs, _UNRESOLVED)
    return reach


def _file_edges(path: str, text: str, tracked: set[str], test: bool, mod_rs: bool,
                unresolved: set[str]) -> list[tuple[str, bool, bool]]:
    """The (file, test-only, mod-rs) edges a Rust file adds to the walk; each
    edge the guard cannot follow goes to `unresolved` instead."""
    edges = []
    for decl in code.mod_declarations(text):
        candidates = [c for c in code.resolve_mod(path, decl, mod_rs) if c in tracked]
        alternatives = [c for c in code.cfg_path_alternatives(path, decl, mod_rs) if c in tracked]
        if decl.inline_cfg:
            unresolved.add(f"{path}:{decl.line} mod {decl.name} (an inline module around "
                           "it picks its path by cfg_attr, which the resolver does not "
                           "follow: extend resolve_mod)")
        elif not candidates and not alternatives and decl.in_macro:
            unresolved.add(f"{path}:{decl.line} mod {decl.name} (inside macro input, "
                           "which may emit it: give it a file or move it out of the macro)")
        elif not candidates and not alternatives:
            unresolved.add(f"{path}:{decl.line} mod {decl.name}")
        for child in candidates[:1]:
            edges.append((child, test or decl.test_only,
                          decl.path_attr is not None or child.endswith("/mod.rs")))
        for child in alternatives:
            edges.append((child, test or decl.test_only, True))
    for line in code.metavariable_mods(text):
        unresolved.add(f"{path}:{line} mod $... (a macro builds the module name, which "
                       "the guard cannot follow: declare the module by name)")
    for line, what in code.hidden_includes(text):
        unresolved.add(f"{path}:{line} {what}, which may include a file the guard cannot "
                       "see: call include! by name with one string literal")
    # `include!` compiles another file's text in place
    # (src/credentials.rs includes tests/auth_windows_private_state/mod.rs).
    for macro, literal, line, site_test_only in code.includes(text):
        if literal is None:
            unresolved.add(f"{path}:{line} {macro}! with an argument the guard cannot "
                           "follow: give it one string literal without a backslash")
            continue
        target = posixpath.normpath(posixpath.join(posixpath.dirname(path), literal))
        if macro != "include":
            continue
        if target in tracked:
            edges.append((target, test or site_test_only, mod_rs))
        else:
            unresolved.add(f"{path}:{line} include! of {target}, which is not a tracked file")
    return edges


def _rust_files():
    globs = [g for g in _globs() if g.language == "rust"]
    return sorted(p for p in _tracked() if p.endswith(".rs") and code.matching_glob(globs, p))


def test_every_rust_file_a_glob_matches_is_compiled_only_for_tests():
    reach = _rust_reach()
    wrong = {p: sorted(reach.get(p, ())) for p in _rust_files() if reach.get(p) != {True}}
    assert not wrong, (
        "these files match a test-only glob but are not compiled only for tests "
        "([] = no crate reaches them, False = a non-test build compiles them); "
        "declare each with #[cfg(test)] or rename it: " + repr(wrong))


def test_every_module_declaration_resolves_to_a_tracked_file():
    # A declaration the resolver cannot place would drop an edge silently,
    # and the guard above would pass on a file it never saw compiled.
    _rust_reach()
    assert sorted(_UNRESOLVED) == []


def test_the_reach_finds_the_crates_and_their_tests():
    # A resolver that found nothing would pass the guard above vacuously.
    reach = _rust_reach()
    assert reach.get("rust/shim/src/main.rs") == {False}
    assert reach.get("rust/shim/src/cli/update/documents.rs") == {False}
    assert reach.get("rust/shim/src/cli/update/postgres_tests.rs") == {True}
    assert reach.get("rust/shared/native_provision_tests.rs") == {True}
    assert len([p for p, ctx in reach.items() if ctx == {False}]) > 300
    assert len(_rust_files()) > 100


def test_no_cargo_target_but_a_test_points_into_a_test_only_file():
    globs = _globs()
    for manifest in (p for p in _tracked() if p.endswith("Cargo.toml") and p.startswith("rust/")):
        data = tomllib.loads(_text(manifest))
        crate = posixpath.dirname(manifest)
        for kind in ("lib", "bin", "bench", "example"):
            entries = data.get(kind, [])
            for entry in [entries] if isinstance(entries, dict) else entries:
                path = posixpath.normpath(posixpath.join(crate, entry.get("path", "")))
                assert not code.matching_glob(globs, path), f"{manifest} [{kind}] {path}"
        build = (data.get("package") or {}).get("build")
        if isinstance(build, str):
            assert not code.matching_glob(globs, posixpath.normpath(posixpath.join(crate, build)))


def test_no_production_code_includes_a_test_only_file():
    globs = _globs()
    reach = _rust_reach()
    for path in (p for p in _tracked() if p.endswith(".rs")):
        if reach.get(path) == {True} or code.matching_glob(globs, path):
            continue
        for _, literal, line, test_only in code.includes(_text(path)):
            if literal is None:
                continue             # unfollowable: the reach test reports it
            target = posixpath.normpath(posixpath.join(posixpath.dirname(path), literal))
            assert test_only or not code.matching_glob(globs, target), (
                f"{path}:{line} includes test-only {target} outside a #[cfg(test)] item")


def _unread_exceptions(exceptions, crates: dict[str, str], reach: dict[str, set[bool]], text) -> list:
    """The (package, file) entries that no line of the package a non-test
    build compiles embeds, whatever feature, platform or profile that build
    needs. A file outside every crate folder (rust/shared) counts for each."""
    read = set()
    for path, contexts in reach.items():
        if False not in contexts:
            continue
        package = next((n for n, folder in crates.items() if path.startswith(folder + "/")), None)
        for _, literal, _, test_only in code.includes(text(path)):
            if literal is not None and not test_only:
                read.add((package, posixpath.normpath(posixpath.join(posixpath.dirname(path), literal))))
    return sorted((p, f) for p, f in exceptions if not {(p, f), (None, f)} & read)


def test_every_test_data_file_a_shipped_program_may_read_is_still_read():
    # The dep-info check judges one build at a time, and a build that does not
    # read a file cannot tell whether another one does. The source can.
    spec = importlib.util.spec_from_file_location("codeql_depinfo_lists", ROOT / "ops" / "codeql_depinfo.py")
    depinfo = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = depinfo
    spec.loader.exec_module(depinfo)
    crates = {"pseudolife-stdio": "rust/shim", "pseudolife-daemon": "rust/daemon"}
    assert {package for package, _ in depinfo.SHIPPED_DATA} <= set(crates)
    unread = _unread_exceptions(depinfo.SHIPPED_DATA, crates, _rust_reach(), _text)
    assert unread == [], ("no shipped code embeds these files any more; delete their entries from "
                          f"SHIPPED_DATA in ops/codeql_depinfo.py: {unread}")


@pytest.mark.parametrize("path, contexts, line, read", [
    ("rust/shim/src/a.rs", {False}, 'const P: &str = include_str!("../../../evals/p.md");', True),
    ("rust/shim/src/a.rs", {False, True}, 'const P: &str = include_str!("../../../evals/p.md");', True),
    # Read by one platform, feature or profile only.
    ("rust/shim/src/a.rs", {False}, '#[cfg(windows)]\nconst P: &str = include_str!("../../../evals/p.md");', True),
    ("rust/shim/src/a.rs", {False}, '#[cfg(all(feature = "x", not(debug_assertions)))]\n'
                                    'const P: &str = include_str!("../../../evals/p.md");', True),
    ("rust/shared/a.rs", {False}, 'const P: &str = include_str!("../../evals/p.md");', True),
    # Only tests read it, or only a comment, or another package.
    ("rust/shim/src/a.rs", {False}, '#[cfg(test)]\nmod tests { const P: &str = include_str!("../../../evals/p.md"); }',
     False),
    ("rust/shim/src/a.rs", {True}, 'const P: &str = include_str!("../../../evals/p.md");', False),
    ("rust/shim/src/a.rs", {False}, '// include_str!("../../../evals/p.md")', False),
    ("rust/daemon/src/a.rs", {False}, 'const P: &str = include_str!("../../../evals/p.md");', False),
])
def test_an_exception_is_used_when_any_shipped_build_reads_its_file(path, contexts, line, read):
    crates = {"client": "rust/shim", "daemon": "rust/daemon"}
    unread = _unread_exceptions({("client", "evals/p.md"): "why"}, crates, {path: contexts}, lambda _: line)
    assert (unread == []) == read


# Loaders that make a file's code part of the caller (running a test file in
# a subprocess runs it as a test, which is what the globs allow).
_LOADERS = {"spec_from_file_location", "run_path", "run_module", "import_module",
            "SourceFileLoader", "load_source", "__import__"}


def _imported(tree: ast.AST) -> list[tuple[str, int]]:
    """(module path component, line) of each module the file imports or loads."""
    names = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            names += [(part, node.lineno) for a in node.names for part in a.name.split(".")]
        elif isinstance(node, ast.ImportFrom):
            names += [(part, node.lineno) for part in (node.module or "").split(".")]
            names += [(a.name, node.lineno) for a in node.names]
        elif isinstance(node, ast.Call):
            func = node.func
            called = func.attr if isinstance(func, ast.Attribute) else getattr(func, "id", "")
            if called in _LOADERS:
                for arg in ast.walk(node):
                    if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                        stem = posixpath.basename(arg.value.replace("\\", "/")).removesuffix(".py")
                        names += [(part, node.lineno) for part in stem.split(".")]
    return names


# Test modules that CI or harness tooling (never the product, the plugin or
# ops/) imports for a helper they define; they still run only in CI. Each
# entry is (importer, test-only module it imports): a new one is a reviewed
# edit here.
CI_TOOLING_IMPORTS = {
    # The CI coverage contract reuses the workflow reader its tests define.
    ("rust/ci/inventory.py", "test_workflow"),
    # The schema harness replays the executor equivalence its test defines.
    ("rust/daemon/harness/schema_cases.py", "test_schema_executor"),
}


def test_no_python_outside_the_test_only_files_imports_one():
    globs = [g for g in _globs() if g.language == "python"]
    test_only = {posixpath.basename(p).removesuffix(".py")
                 for p in _tracked() if p.endswith(".py") and code.matching_glob(globs, p)}
    wrong, used = [], set()
    for path in (p for p in _tracked() if p.endswith(".py")):
        if code.matching_glob(globs, path):
            continue
        try:
            tree = ast.parse(_text(path), filename=path)
        except SyntaxError:
            continue                # a fixture of broken Python is not an importer
        for name, line in _imported(tree):
            if name not in test_only:
                continue
            if (path, name) in CI_TOOLING_IMPORTS:
                used.add((path, name))
            else:
                wrong.append(f"{path}:{line} loads {name}")
    assert not wrong, ("a module that is not test-only loads a test-only one, so a glob "
                       "would hide code it runs from CodeQL: " + "; ".join(wrong))
    assert used == CI_TOOLING_IMPORTS, f"stale allowances: {CI_TOOLING_IMPORTS - used}"
    assert all(p.startswith(("rust/ci/", "rust/daemon/harness/")) for p, _ in CI_TOOLING_IMPORTS)


def test_the_dismissed_test_alerts_of_2026_are_test_code_and_the_others_are_not():
    # Locations of alerts dismissed by hand before this definition existed.
    sample = {
        ("rust/shim/src/cli/installer/preflight_tests.rs", 234): True,
        ("rust/shim/src/cli/update/postgres_tests.rs", 569): True,
        ("rust/shim/src/cli/update/tests.rs", 244): True,
        ("rust/shim/tests/board_policy.rs", 43): True,
        ("tests/test_move_cli.py", 636): True,
        ("rust/daemon/harness/test_mcp_validation.py", 195): True,
        # Production code dismissed as a false positive stays production.
        ("rust/shim/src/cli/test_login/scram.rs", 33): False,
        ("rust/shared/native_provision.rs", 42): False,
        ("rust/cli_harness/runner.py", 419): False,
    }
    for (path, line), expected in sample.items():
        text = _text(path) if (ROOT / path).is_file() else None
        assert (code.test_code_reason(_globs(), path, line, line, text) is not None) is expected, path


# --- the glob grammar ------------------------------------------------------------

@pytest.mark.parametrize("glob, path, matches", [
    ("**/*_tests.rs", "rust/shim/src/a_tests.rs", True),
    ("**/*_tests.rs", "a_tests.rs", True),
    ("**/*_tests.rs", "rust/shim/src/a_tests.rs.bak", False),
    ("**/*_tests.rs", "rust/shim/src/tests.rs", False),
    ("**/tests.rs", "rust/shim/src/cli/tests.rs", True),
    ("**/tests.rs", "rust/shim/src/cli/attests.rs", False),
    ("rust/*/tests/**", "rust/shim/tests/a.rs", True),
    ("rust/*/tests/**", "rust/shim/tests/common/mod.rs", True),
    ("rust/*/tests/**", "rust/shim/src/tests/a.rs", False),
    ("rust/*/tests/**", "rust/a/b/tests/a.rs", False),
    ("**/test_*.py", "tests/test_a.py", True),
    ("**/test_*.py", "rust/ci/test_a.py", True),
    ("**/test_*.py", "ops/testing_a.py", False),
    ("**/test_*.py", "ops/latest_a.py", False),
    ("**/test_*.py", "tests/test_a.pyc", False),
    ("a/**/b.rs", "a/b.rs", True),
    ("a/**/b.rs", "a/x/y/b.rs", True),
])
def test_globs_match_within_segments(glob, path, matches):
    assert bool(code.compile_glob(glob).fullmatch(path)) is matches


@pytest.mark.parametrize("glob", ["**", "/abs/*.rs", "a/**b/c", "a/?.rs", "a/[ab].rs",
                                  "a//b", "a/../b", "dir/", ""])
def test_globs_outside_the_grammar_are_refused(glob):
    with pytest.raises(ValueError):
        code.compile_glob(glob)


def test_the_definition_refuses_an_unknown_shape():
    with pytest.raises(ValueError):
        code.load_definition('{"schema": 1, "globs": [{"glob": "**/*.rs", "language": "go", "why": "x"}]}')
    with pytest.raises(ValueError):
        code.load_definition('{"schema": 2, "globs": []}')
    with pytest.raises(ValueError):
        code.load_definition('{"schema": 1, "globs": [{"glob": "**/*.rs", "language": "rust"}]}')


# --- the #[cfg(test)] reader and its near misses ----------------------------------

PRODUCTION = """\
pub fn run(password: &str) {
    println!("{}", password);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs() {
        run("hunter2");
    }
}

pub fn after() {
    let _ = 1;
}
"""


def _reason(text: str, line: int, end: int | None = None, path: str = "rust/x/src/lib.rs"):
    return code.test_code_reason(_globs(), path, line, end or line, text)


def test_a_line_inside_a_cfg_test_module_is_test_code():
    assert _reason(PRODUCTION, 11) == "inside a #[cfg(test)] item (lines 5-13)"
    assert _reason(PRODUCTION, 5) is not None and _reason(PRODUCTION, 13) is not None


def test_the_line_after_the_closing_brace_is_not():
    assert _reason(PRODUCTION, 14) is None
    assert _reason(PRODUCTION, 15) is None
    assert _reason(PRODUCTION, 2) is None


def test_an_alert_spanning_out_of_the_item_is_not():
    assert _reason(PRODUCTION, 12, 15) is None


@pytest.mark.parametrize("attribute", [
    "#[cfg(not(test))]",
    '#[cfg(any(test, feature = "x"))]',
    '#[cfg_attr(test, allow(dead_code))]',
    '#[cfg(all(any(test, unix), windows))]',
    '#[cfg(all(not(test), unix))]',
    '#[cfg(feature = "test")]',
    '#[cfg(tests)]',
])
def test_attributes_that_do_not_make_an_item_test_only(attribute):
    text = f"{attribute}\nmod helpers {{\n    fn f() {{}}\n}}\n"
    assert _reason(text, 3) is None


@pytest.mark.parametrize("attribute", ["#[cfg(test)]", '#[cfg(all(test, feature = "x"))]',
                                       '#[cfg(all(unix, test))]', "#[cfg( test )]",
                                       '#[cfg(all(all(test, unix), feature = "y"))]'])
def test_attributes_that_do(attribute):
    text = f"#[allow(dead_code)]\n{attribute}\npub(crate) mod helpers {{\n    fn f() {{}}\n}}\n"
    assert _reason(text, 4) is not None


def test_cfg_test_inside_a_comment_or_string_is_not_an_attribute():
    text = ('// #[cfg(test)]\nmod a {\n    fn f() {}\n}\n'
            '/* #[cfg(test)] */ mod b {\n    fn g() {}\n}\n'
            'const S: &str = "#[cfg(test)] mod c {";\nmod d {\n    fn h() {}\n}\n')
    assert all(_reason(text, line) is None for line in range(1, 12))


def test_braces_in_strings_chars_and_comments_do_not_move_the_end():
    text = ('#[cfg(test)]\nmod tests {\n    const A: char = \'}\';\n    const B: &str = "}}}";\n'
            '    const C: &str = r#"}"#;\n    // }\n    /* } /* } */ } */\n    fn f<\'a>(x: &\'a str) {}\n'
            '}\n\nfn production() {}\n')
    assert _reason(text, 8) is not None
    assert _reason(text, 9) is not None
    assert _reason(text, 11) is None


def test_an_attribute_on_a_field_or_variant_is_not_an_item():
    text = ("struct S {\n    #[cfg(test)]\n    a: u8,\n    b: String,\n}\n"
            "enum E {\n    #[cfg(test)]\n    A,\n    B,\n}\n")
    assert all(_reason(text, line) is None for line in range(1, 11))


def test_a_cfg_test_statement_is_not_an_item():
    text = "fn f() {\n    #[cfg(test)]\n    let x = 1;\n    let y = 2;\n}\n"
    assert all(_reason(text, line) is None for line in range(1, 6))


def test_items_end_at_their_semicolon():
    text = '#[cfg(test)]\nconst X: [u8; 2] = [1, 2];\nconst Y: &str = "prod";\n'
    assert _reason(text, 2) is not None
    assert _reason(text, 3) is None


def test_an_unreadable_file_is_never_test_code():
    text = '#[cfg(test)]\nmod tests {\n    const S: &str = "unterminated;\n}\n'
    assert _reason(text, 2) is None


def test_a_test_looking_production_file_name_is_not_test_code():
    for path in ("rust/shim/src/cli/test_login/scram.rs", "rust/shim/src/attests.rs",
                 "ops/testing_tools.py", "rust/shim/src/tests_runner.rs"):
        assert code.test_code_reason(_globs(), path, 1, 1, "fn f() {}\n") is None, path


def test_module_declarations_and_their_paths():
    text = ('mod plain;\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\n#[path = "x_tests.rs"]\nmod x;\n'
            'mod outer {\n    mod inner;\n}\n#[cfg(test)]\nmod t {\n    mod deep;\n}\n')
    decls = {d.name: d for d in code.mod_declarations(text)}
    assert not decls["plain"].test_only and decls["tests"].test_only
    assert decls["x"].path_attr == "x_tests.rs" and decls["x"].test_only
    assert decls["inner"].inline == ("outer",) and not decls["inner"].test_only
    assert decls["deep"].test_only
    assert code.resolve_mod("a/b.rs", decls["plain"], False) == ["a/b/plain.rs", "a/b/plain/mod.rs"]
    assert code.resolve_mod("a/mod.rs", decls["plain"], True) == ["a/plain.rs", "a/plain/mod.rs"]
    assert code.resolve_mod("a/b.rs", decls["x"], False) == ["a/x_tests.rs"]
    assert code.resolve_mod("a/b.rs", decls["inner"], False) == ["a/b/outer/inner.rs",
                                                                 "a/b/outer/inner/mod.rs"]


def test_cfg_test_inside_a_macro_is_not_test_code():
    # A macro decides what it emits; its input's attributes decide nothing.
    text = ("some_macro! {\n    #[cfg(test)]\n    mod t {\n        fn f() {}\n    }\n}\n"
            "macro_rules! m {\n    () => {\n        #[cfg(test)]\n        mod u {\n"
            "            fn g() {}\n        }\n    };\n}\n")
    assert all(_reason(text, line) is None for line in range(1, 15))


@pytest.mark.parametrize("before, counts", [
    ("#[my_crate::rewrite]", False),
    ('#[cfg_attr(unix, path = "x.rs")]', False),
    ("#[allow(dead_code)]", True),
    ("/// docs\n#[doc(hidden)]", True),
    ("#[rustfmt::skip]", True),
])
def test_only_inert_attributes_may_come_before_the_cfg(before, counts):
    text = f"{before}\n#[cfg(test)]\nmod t {{\n    fn f() {{}}\n}}\n"
    line = text.count("\n", 0, text.index("fn f")) + 1
    assert (_reason(text, line) is not None) is counts


# A build that sets the `test` cfg itself, in any of the forms cargo, rustc
# and their config files accept (built by concatenation, so this file does
# not match itself).
CFG_TEST = re.compile("rustc-cfg=" + "test" + r"\b|--cfg[ =]+" + "test" + r"\b"
                      + r"""|["']--cfg["']\s*,\s*["']""" + "test" + """["']""")


def test_nothing_sets_the_test_cfg_outside_cargo_test():
    # Every reading of #[cfg(test)] above assumes only a test build sets it.
    hits = [p for p in _tracked()
            if p.endswith((".rs", ".toml", ".yml", ".yaml", ".sh", ".ps1", ".py"))
            and p != "tests/test_codeql_test_code.py" and CFG_TEST.search(_text(p))]
    assert hits == []


# Where the product lives: code that ships or runs on a user's host. None of
# it may name a test-only Python file outside a comment, since naming one is
# how a launcher would run it as something other than a test.
PRODUCT = re.compile(r"(plugin/|frontend/src/|rust/(daemon|shim|shared)/src/|rust/shared/"
                     r"|ops/install[^/]*$|ops/update[^/]*$|ops/Dockerfile)")


def test_no_product_code_names_a_test_only_python_file():
    globs = [g for g in _globs() if g.language == "python"]
    names = {posixpath.basename(p) for p in _tracked() if code.matching_glob(globs, p)}
    pattern = re.compile(r"\b(" + "|".join(re.escape(n) for n in sorted(names)) + r")\b")
    reach = _rust_reach()
    wrong = []
    for path in _tracked():
        if not PRODUCT.match(path) or path.endswith((".md", ".test.ts")) or reach.get(path) == {True}:
            continue
        if path.endswith(".json") and not path.startswith("plugin/"):
            # Data, not a launcher; the plugin's JSON (hooks.json) holds commands.
            continue
        try:
            text = _text(path)
        except UnicodeDecodeError:
            continue                  # an image or other binary asset
        for number, line in enumerate(text.splitlines(), 1):
            block = path.endswith((".rs", ".ts", ".tsx", ".js", ".mjs", ".cjs", ".css"))
            code_part = re.split(r"(^|\s)(#|//|/\*|REM\b)" + (r"|^\s*\*" if block else ""),
                                 line, maxsplit=1)[0]
            if pattern.search(code_part):
                wrong.append(f"{path}:{number}")
    assert wrong == []


def test_an_attribute_on_a_generic_parameter_is_not_an_item():
    # `#[cfg(test)]` on a const generic removes the parameter, not the function.
    text = ("pub fn prod<#[cfg(test)] const N: usize>() {\n    secret();\n}\n"
            "impl<#[cfg(test)] T> Thing<T> {\n    fn f() {}\n}\n")
    assert all(_reason(text, line) is None for line in range(1, 7))


@pytest.mark.parametrize("text, line", [
    ("let a = secret(); #[cfg(test)] mod t {\n    fn f() {}\n}\n", 1),
    ("#[cfg(test)]\nmod t {\n    fn f() {}\n} fn prod() { secret(); }\n", 4),
    ("#[cfg(test)]\nmod t {\n    fn f() {}\n}; fn prod() { secret(); }\n", 4),
])
def test_an_item_sharing_a_line_with_other_code_is_not_test_code(text, line):
    # An alert names lines, so a line holding production code too never counts.
    assert _reason(text, line) is None


def test_an_item_ending_in_brace_and_semicolon_stays_test_code():
    # The near miss: the `;` after `use a::{..}` or a struct literal is the item's own.
    text = "#[cfg(test)]\nuse a::{\n    b,\n};\nfn prod() {}\n"
    assert _reason(text, 3) is not None and _reason(text, 4) is not None
    assert _reason(text, 5) is None


@pytest.mark.parametrize("before, counts", [
    ("#[inline::rewrite]", False),
    ("#[doc::anything]", False),
    ("#[clippy::too_many_lines]", True),
    ("#[inline(always)]", True),
    ('#[path = "t.rs"]', True),
])
def test_an_inert_attribute_is_the_name_alone(before, counts):
    text = f"{before}\n#[cfg(test)]\nmod t {{\n    fn f() {{}}\n}}\n"
    assert (_reason(text, 4) is not None) is counts


@pytest.mark.parametrize("outer, counts", [
    ("#[tokio::main]\nasync fn main() {", False),
    ("#[my_macro]\nmod outer {", False),
    ("#[allow(dead_code)]\nmod outer {", True),
    ("mod outer {", True),
])
def test_an_item_inside_an_attribute_macros_item_is_not_test_code(outer, counts):
    # An attribute macro may re-emit its item's body however it likes.
    text = f"{outer}\n    #[cfg(test)]\n    mod t {{\n        fn f() {{}}\n    }}\n}}\n"
    line = text.count("\n", 0, text.index("fn f")) + 1
    assert (_reason(text, line) is not None) is counts


def test_an_inline_modules_path_and_cfg_attr_paths_resolve():
    text = ('#[path = "../dream"]\nmod dream {\n    pub mod cursors;\n}\n'
            '#[cfg_attr(unix, path = "sys/unix.rs")]\n#[cfg_attr(windows, path = "sys/win.rs")]\n'
            'mod sys;\n')
    decls = {d.name: d for d in code.mod_declarations(text)}
    assert decls["cursors"].inline == ("../dream",)
    assert code.resolve_mod("rust/d/src/bin/c.rs", decls["cursors"], True) == [
        "rust/d/src/dream/cursors.rs", "rust/d/src/dream/cursors/mod.rs"]
    assert decls["sys"].cfg_paths == ("sys/unix.rs", "sys/win.rs")
    assert code.cfg_path_alternatives("a/lib.rs", decls["sys"], True) == [
        "a/sys/unix.rs", "a/sys/win.rs"]


def test_the_import_reader_sees_every_loader():
    tree = ast.parse("import importlib, runpy\nimportlib.import_module('tests.test_alpha')\n"
                     "runpy.run_module('pkg.test_beta')\n__import__('test_gamma')\n")
    names = {name for name, _ in _imported(tree)}
    assert {"test_alpha", "test_beta", "test_gamma"} <= names


@pytest.mark.parametrize("text, hit", [
    ('rustflags = ["--cfg", "test"]', True),
    ("RUSTFLAGS='--cfg test'", True),
    ("cargo:rustc-cfg=test", True),
    ("rustflags = ['--cfg', 'test']", True),
    ("RUSTFLAGS='--cfg  test'", True),
    ('rustflags = ["--cfg", "testing"]', False),
    ("--cfg tests_enabled", False),
])
def test_the_cfg_marker_reads_every_form(text, hit):
    assert bool(CFG_TEST.search(text)) is hit


def test_an_attribute_macros_item_with_a_const_generic_header_covers_its_body():
    # `<{ N }>` in the header is not the body, so the macro's item still
    # covers `helper`, which it may re-emit without its cfg.
    text = ("#[my_macro]\nimpl Trait for S<{ N }> {\n    #[cfg(test)]\n    fn helper() {\n"
            "        secret();\n    }\n}\n")
    assert code.test_only_spans(text) == []
    plain = text.replace("#[my_macro]\n", "")
    assert code.test_only_spans(plain) == [(2, 5)]


@pytest.mark.parametrize("outer", ["#[test]\nfn t() {", "#[derive(Debug)]\nmod outer {"])
def test_a_shadowable_prelude_attribute_may_rewrite_its_item(outer):
    # `use tokio::test;` makes `#[test]` an attribute macro.
    text = f"{outer}\n    #[cfg(test)]\n    mod t {{\n        fn f() {{}}\n    }}\n}}\n"
    assert code.test_only_spans(text) == []


def test_a_cfg_test_declaration_sharing_a_line_is_still_test_only_for_reach():
    # Line sharing rules out an alert's lines, not what the module compiles to.
    decls = {d.name: d for d in code.mod_declarations("mod a; #[cfg(test)] mod t;\n")}
    assert decls["t"].test_only and not decls["a"].test_only


def test_a_mod_inside_macro_input_stays_an_edge_never_made_test_only():
    # The macro may emit it, so the guard follows it (and fails on it when it
    # resolves to nothing); an attribute inside the input decides nothing.
    text = ("macro_rules! m {\n    (mod $x:ident;) => {};\n}\n"
            "m!(#[cfg(test)] mod example;);\nmod real;\n")
    decls = {d.name: d for d in code.mod_declarations(text)}
    assert sorted(decls) == ["example", "real"]
    assert decls["example"].in_macro and not decls["example"].test_only
    assert not decls["real"].in_macro


@pytest.mark.parametrize("text", [
    "#[cfg(test)]\nfn t<T>() where T: Copy, {\n    f();\n}\nfn prod() {\n    secret();\n}\n",
    "#[cfg(test)]\nfn t() -> Vec<u8> where u8: Copy, {\n    f();\n}\nfn prod() {\n    secret();\n}\n",
])
def test_a_where_clauses_trailing_comma_ends_the_header(text):
    # The body after `where T: Copy,` is the body: the item ends at its `}`.
    assert code.test_only_spans(text) == [(1, 4)]
    assert _reason(text, 6) is None


@pytest.mark.parametrize("text", [
    "#[cfg(test)]\nconst N: usize = {\n    1\n};\nfn prod() {}\n",
    "#[cfg(test)]\nfn t() -> S<1, { 2 }> {\n    f();\n}\nfn prod() {}\n",
    "#[cfg(test)]\nfn t() where T: X<1 < 2, {\n    f();\n}\nfn prod() {\n    secret();\n}\n",
])
def test_an_item_whose_header_holds_a_block_is_never_test_code(text):
    # Stepping over a header block only lengthens the item, so a test item
    # read that way could run on over production code: fail closed.
    assert code.test_only_spans(text) == []
    assert all(_reason(text, line) is None for line in range(1, text.count("\n") + 1))


def test_an_outermost_inline_modules_path_is_relative_to_the_files_folder():
    # rustc loads p/z.rs from a.rs for this (checked by hand, 7 December 2026).
    text = '#[path = "p"]\nmod m {\n    mod z;\n}\nmod plain {\n    mod y;\n}\n'
    decls = {d.name: d for d in code.mod_declarations(text)}
    assert code.resolve_mod("src/a.rs", decls["z"], False)[0] == "src/p/z.rs"
    assert code.resolve_mod("src/a.rs", decls["y"], False)[0] == "src/a/plain/y.rs"


def test_an_inline_module_choosing_its_path_by_cfg_attr_is_flagged():
    text = '#[cfg_attr(windows, path = "w")]\nmod m {\n    mod z;\n}\n'
    (decl,) = code.mod_declarations(text)
    assert decl.inline_cfg


@pytest.mark.parametrize("text, expected", [
    ('include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/mod.rs"));\n',
     [("include", None)]),
    ("include_str!(some_path!());\n", [("include_str", None)]),
    ('include!("a/b.rs");\n', [("include", "a/b.rs")]),
    ('include_str!(\n    "fixtures/x.json"\n);\n', [("include_str", "fixtures/x.json")]),
    # The near miss: build output is never a tracked file.
    ('include_bytes!(concat!(env!("OUT_DIR"), "/stub.bin"));\n', []),
    ('include_bytes!(concat!(env!("OUT_DIR"), "/a", "/b.bin",));\n', []),
    ('include!["a/b.rs"];\n', [("include", "a/b.rs")]),
    ('mod m { include!{"a/b.rs"} }\n', [("include", "a/b.rs")]),
    ('include_str![concat!(env!("CARGO_MANIFEST_DIR"), "/x")];\n', [("include_str", None)]),
    ('include!("a/b.rs",);\n', [("include", "a/b.rs")]),
    ('include!("tests\\\\common.rs");\n', [("include", None)]),
    ('include!("tests/common\\x2ers");\n', [("include", None)]),
    ('include!("../x/../tests/common.rs");\n', [("include", "../x/../tests/common.rs")]),
    ('include!(concat!(env!("OUT_DIR"), "/../../src/x.rs"));\n', [("include", None)]),
    ('include!(concat!(env!("OUT_DIR"), "/a\\\\b.rs"));\n', [("include", None)]),
    ('r#include!("a/b.rs");\n', [("include", "a/b.rs")]),
    # concat! joins its literals, so the `..` is split across two of them.
    ('include!(concat!(env!("OUT_DIR"), "/.", "./", "tests/x.rs"));\n', [("include", None)]),
    ('include!(concat!(env!("OUT_DIR"), "/a.", ".b", "/c.rs"));\n', []),   # `a..b`, not `..`
], ids=["manifest-dir-concat", "macro-arg", "literal", "multi-line-literal", "out-dir",
        "out-dir-several", "brackets", "braces", "brackets-unfollowable", "trailing-comma",
        "backslash", "escape", "dot-dot-followed", "out-dir-dot-dot", "out-dir-backslash",
        "raw-name", "out-dir-split-dot-dot", "out-dir-dots-in-a-name"])
def test_an_include_the_guard_cannot_follow_is_reported(text, expected):
    assert [(m, lit) for m, lit, _, _ in code.includes(text)] == expected


def test_a_mod_named_by_a_macro_metavariable_is_reported():
    text = ("macro_rules! m {\n    ($n:ident) => {\n        mod $n;\n    };\n}\n"
            "m!(foo_tests);\nmod real;\n")
    assert code.metavariable_mods(text) == [3]
    assert code.metavariable_mods("mod real;\nmacro_rules! m { () => { mod fixed; } }\n") == []


@pytest.mark.parametrize("ext", [".mjs", ".cjs", ".jsx", ".mts", ".cts", ".html", ".vue", ".py"])
def test_the_language_check_flags_another_languages_file_under_a_rust_glob(ext):
    glob = next(g for g in _globs() if g.glob == "rust/*/tests/**")
    paths = [f"rust/shim/tests/fixtures/x{ext}", "rust/shim/tests/a.rs",
             "rust/shim/tests/fixtures/data.json"]       # data, the near miss
    assert _strays(glob, paths) == [f"rust/shim/tests/fixtures/x{ext}"]


@pytest.mark.parametrize("text, expected", [
    ('use std::include as inc;\ninc!("x.rs");\n', [(1, "include renamed by `use ... as`")]),
    ("pub use std::{\n    include_str as text,\n    vec,\n};\n",
     [(2, "include_str renamed by `use ... as`")]),
    ("use std::r#include as inc;\n", [(1, "include renamed by `use ... as`")]),
    ('macro_rules! m {\n    ($m:ident) => {\n        $m!("x.rs")\n    };\n}\n',
     [(3, "$m! (a macro call named by a metavariable)")]),
    ("macro_rules! m {\n    ($m:path) => { $m![1] };\n}\n",
     [(2, "$m! (a macro call named by a metavariable)")]),
    # The near misses.
    ("use std::include;\nuse std::vec as v;\n", []),
    ("fn f(include: u8) -> u32 {\n    include as u32\n}\n", []),
    ("use std::vec;\nfn f(include: u8) -> u32 {\n    include as u32\n}\n", []),
    ("fn f() -> impl Sized + use<> {\n    let include = 1u8;\n    include as u32\n}\n", []),
    ("macro_rules! m {\n    ($x:expr) => { $x != 1 };\n}\n", []),
    ("macro_rules! m {\n    () => { $crate::inner!() };\n}\n", []),
], ids=["use-as", "use-group-as", "use-raw-as", "metavariable-call", "metavariable-brackets",
        "use-plain", "cast", "use-then-cast", "precise-capture-cast", "not-equal",
        "dollar-crate"])
def test_an_include_called_under_another_name_is_reported(text, expected):
    assert code.hidden_includes(text) == expected


@pytest.mark.parametrize("text, expected", [
    ('include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/mod.rs"));\n',
     "include! with an argument the guard cannot follow"),
    ("macro_rules! m {\n    ($n:ident) => {\n        mod $n;\n    };\n}\n", "mod $..."),
    ('include!["missing.rs"];\n', "include! of rust/c/src/missing.rs, which is not a tracked file"),
    ("mod gone;\n", "mod gone"),
    ('#[cfg_attr(unix, path = "u")]\nmod outer {\n    mod inner;\n}\n',
     "mod inner (an inline module around it picks its path by cfg_attr"),
    ("m! {\n    mod hidden;\n}\n", "mod hidden (inside macro input"),
    ("use std::include as inc;\n", "include renamed by `use ... as`, which may include"),
    ("macro_rules! m {\n    ($m:ident) => { $m!(\"x.rs\") };\n}\n",
     "$m! (a macro call named by a metavariable), which may include"),
], ids=["unfollowable-include", "metavariable-mod", "untracked-include", "unresolved-mod",
        "inline-cfg-attr", "in-macro", "renamed-include", "metavariable-macro"])
def test_an_edge_the_walk_cannot_follow_is_reported(text, expected):
    unresolved: set[str] = set()
    code_edges = _file_edges("rust/c/src/lib.rs", text, {"rust/c/src/lib.rs"}, False, True,
                             unresolved)
    assert code_edges == []
    assert len(unresolved) == 1 and expected in next(iter(unresolved))


def test_a_followable_include_is_an_edge_not_a_report():
    unresolved: set[str] = set()
    edges = _file_edges("rust/c/src/lib.rs", 'include!("../tests/common.rs");\n',
                        {"rust/c/src/lib.rs", "rust/c/tests/common.rs"}, False, True, unresolved)
    assert edges == [("rust/c/tests/common.rs", False, True)] and unresolved == set()
