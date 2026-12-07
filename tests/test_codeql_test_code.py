"""What counts as test code for CodeQL (ops/codeql_test_code.py).

Two kinds of test here:

* the guard: every glob of `.github/codeql/test-only-paths.json` matches
  only files compiled or run solely as tests, checked over the whole
  tracked tree, so a production file that later takes a test-looking name
  fails here before CodeQL stops reading it or `integrate.py merge`
  dismisses an alert in it; and the CodeQL config ignores exactly the
  globs of the languages whose analysis honours `paths-ignore`;
* the reader: the lexer and the `#[cfg(test)]` span finder, with the near
  misses that must never count as test code.
"""

from __future__ import annotations

import ast
import importlib.util
import posixpath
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


def test_every_glob_matches_something_and_only_its_language():
    suffix = {"rust": (".rs",), "python": (".py",)}
    for glob in _globs():
        matched = [p for p in _tracked() if glob.regex.fullmatch(p)]
        assert matched, f"{glob.glob} matches no tracked file"
        code_files = [p for p in matched if p.endswith((".rs", ".py", ".js", ".ts", ".tsx",
                                                         ".yml", ".yaml"))]
        stray = [p for p in code_files if not p.endswith(suffix[glob.language])]
        assert not stray, f"{glob.glob} ({glob.language}) also matches {stray[:5]}"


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
        text = _text(path)
        for decl in code.mod_declarations(text):
            candidates = [c for c in code.resolve_mod(path, decl, mod_rs) if c in tracked]
            for child in candidates[:1]:
                queue.append((child, test or decl.test_only,
                              decl.path_attr is not None or child.endswith("/mod.rs")))
        # `include!` compiles another file's text in place
        # (src/credentials.rs includes tests/auth_windows_private_state/mod.rs).
        for macro, literal, _, site_test_only in code.includes(text):
            target = posixpath.normpath(posixpath.join(posixpath.dirname(path), literal))
            if macro == "include" and target in tracked:
                queue.append((target, test or site_test_only, mod_rs))
    return reach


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


def test_the_reach_finds_the_crates_and_their_tests():
    # A resolver that found nothing would pass the guard above vacuously.
    reach = _rust_reach()
    assert reach.get("rust/shim/src/main.rs") == {False}
    assert reach.get("rust/shim/src/cli/update/documents.rs") == {False}
    assert reach.get("rust/shim/src/cli/update/postgres_tests.rs") == {True}
    assert reach.get("rust/shared/embedded_pg_tests.rs") == {True}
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
            target = posixpath.normpath(posixpath.join(posixpath.dirname(path), literal))
            assert test_only or not code.matching_glob(globs, target), (
                f"{path}:{line} includes test-only {target} outside a #[cfg(test)] item")


# Loaders that make a file's code part of the caller (running a test file in
# a subprocess runs it as a test, which is what the globs allow).
_LOADERS = {"spec_from_file_location", "run_path", "import_module", "SourceFileLoader",
            "load_source"}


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
                        stem = posixpath.basename(arg.value.replace("\\", "/"))
                        names.append((stem.removesuffix(".py"), node.lineno))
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
        ("rust/shared/embedded_pg.rs", 42): False,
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


def test_nothing_sets_the_test_cfg_outside_cargo_test():
    # Every reading of #[cfg(test)] above assumes only a test build sets it.
    markers = ("rustc-cfg=" + "test", "--cfg " + "test", "--cfg=" + "test")
    hits = [p for p in _tracked() if p.endswith((".rs", ".toml", ".yml", ".yaml", ".sh", ".ps1"))
            and any(marker in _text(p) for marker in markers)]
    assert hits == []
