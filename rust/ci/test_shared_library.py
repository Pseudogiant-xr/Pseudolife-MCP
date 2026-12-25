"""The rules of rust/shared, the library the daemon and the client share.

It has no features, and adds none to its dependencies: a build of one program
and a build of both compile the same files of it, which the check that no
test-only file reaches a product build relies on (tests/test_codeql_depinfo.py).
It never reads its version, which a release cut does not move. And it stays
functions and tables, so neither program's settings can hide in it.

The lists below name what the library uses, not what it may not: a new name
fails until somebody has decided that it stays inside the rules. None of them
brings a file or a variable from outside into a build of the library.
"""
from pathlib import Path
import re
import tomllib

ROOT = Path(__file__).resolve().parents[2]
LIBRARY = ROOT / "rust/shared"
# Packages that compute and reach nothing outside the program.
PACKAGES = {"regex", "serde_json", "sha2", "unicode-casefold", "unicode-normalization"}
# Of std: modules without files, network, processes, environment or clock. Of
# std::io only the error names, and of std::sync only a table built once.
MODULES = "fmt|iter"
MACROS = "assert|assert_eq|format|json|matches|write"
# A path only for the library's tests, and only inside its folder (taken_in).
ATTRIBUTES = r"cfg\(test\)\]|forbid\(unsafe_code\)\]|path = |test\]"
OUTSIDE = re.compile(
    rf"\bstd\b(?!::(?:(?:{MODULES}|io)\b|sync::LazyLock\b))\S*"
    r"|\bio::(?!(?:Error|Result)\b)\S*|\bio as\b"
    rf"|\b(?!(?:{MACROS})!)\w+!(?!=)"
    rf"|#!?\[(?!{ATTRIBUTES})[^\]]*\]?"
    r"|(?<!#\[cfg\(test\)\] )#!?\[path\b")
LITERAL = re.compile(r"""r(#*)".*?"\1|"(?:\\.|[^"\\])*"|'(?:\\.[^']*|[^'\\])'|//[^\n]*|/\*.*?\*/""", re.S)
GROUP = re.compile(r"([\w:]+)::\{([^{}]*)\}")
TAKEN_IN = re.compile(r'(?:#\[path = |\binclude(?:_str|_bytes)?!\(\s*)"([^"]+)"')
# A path on a module with a body names a folder, where its modules are then
# looked for. The library has none, and taken_in() does not follow one.
MODULE_FOLDER = re.compile(r"#!\[path\b|#\[path\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:pub\b(?:\([^)]*\))?\s*)?mod\s+\w+\s*\{")


def outside(text):
    """The first thing in the source that the library may not use, or None."""
    code = LITERAL.sub(lambda found: " " if found[0].startswith("/") else '""', text)
    code = re.sub(r" ?:: ?", "::", " ".join(code.split()))
    while GROUP.search(code):  # use a::{b, c::{d, e}} names a::b, a::c::d and a::c::e
        code = GROUP.sub(lambda found: ", ".join(
            f"{found[1]}::{name.strip()}" for name in found[2].split(",") if name.strip()), code)
    found = OUTSIDE.search(code.replace("::self", ""))
    return found and found[0]


def taken_in(sources):
    """The sources, the files they take in by name, and what those take in."""
    files = [path.resolve() for path in sources]
    for path in files:  # it grows while it runs
        if path.suffix == ".rs":
            found = [(path.parent / name).resolve() for name in TAKEN_IN.findall(path.read_text(encoding="utf-8"))]
            files.extend(target for target in dict.fromkeys(found) if target not in files)
    return files


def manifest_fault(manifest):
    """What the manifest has that the library may not, or None."""
    package, packages = manifest["package"], manifest["dependencies"]
    return next((fault for fault, found in {
        "a table besides package and dependencies": set(manifest) != {"package", "dependencies"},
        "a build script": "build" in package,
        "packages other than PACKAGES": set(packages) != PACKAGES,
        "a dependency with settings of its own": any(
            value != {"workspace": True} for value in packages.values()),
        "a version that moves": package["version"] != "0.1.0",
    }.items() if found), None)


def library_manifest():
    return tomllib.loads((LIBRARY / "Cargo.toml").read_text(encoding="utf-8"))


def test_the_library_has_no_features_and_adds_none():
    assert manifest_fault(library_manifest()) is None
    assert not (LIBRARY / "build.rs").exists()


def test_the_manifest_rule_refuses_what_it_names():
    for table, change in (("features", {"x": []}), ("build-dependencies", {"cc": "1"}), ("lib", {"path": "x.rs"}),
                          ("package", {"build": "build.rs"}), ("package", {"version": "0.33.0"}),
                          ("dependencies", {"reqwest": {"workspace": True}}),
                          ("dependencies", {"regex": {"workspace": True, "features": ["x"]}})):
        manifest = library_manifest()
        manifest[table] = manifest.get(table, {}) | change
        assert manifest_fault(manifest), (table, change)


def test_the_library_is_functions_and_tables():
    sources = sorted((LIBRARY / "src").rglob("*.rs"))
    assert LIBRARY / "src/lib.rs" in sources
    found = {str(path.relative_to(LIBRARY)): outside(path.read_text(encoding="utf-8")) for path in sources}
    assert {path: name for path, name in found.items() if name} == {}, "not in the lists at the top of this file"
    assert "#![forbid(unsafe_code)]" in (LIBRARY / "src/lib.rs").read_text(encoding="utf-8")


def test_the_library_and_its_tests_take_in_files_of_their_folder_only(tmp_path):
    folders = [str(path) for path in LIBRARY.rglob("*.rs") if MODULE_FOLDER.search(path.read_text(encoding="utf-8"))]
    assert folders == [], "give the module a file of its own (mod name;) instead of a body with a folder"
    files = taken_in(LIBRARY.rglob("*.rs"))
    # Also the files beside src/, which tests, examples and a helper module are.
    assert (LIBRARY / "native_provision_tests.rs").resolve() in files
    assert (LIBRARY / "testdata/float_repr_powers.tsv").resolve() in files
    assert [str(path) for path in files if not path.is_relative_to(LIBRARY.resolve())] == []
    assert not [str(path) for path in LIBRARY.rglob("*") if path.is_symlink()]
    (tmp_path / "lib.rs").write_text('#[cfg(test)]\n#[path = "cases.rs"]\nmod cases;', encoding="utf-8")
    (tmp_path / "cases.rs").write_text('const A: &str = include_str!(\n    "../shim/a.tsv");', encoding="utf-8")
    assert taken_in([tmp_path / "lib.rs"])[-1] == (tmp_path / "../shim/a.tsv").resolve()
    for text in ('mod a {\n    #![path = "../shim"]\n    mod b;\n}', '#[path = "../shim"]\nmod a {\n    mod b;\n}',
                 '#[path = "../shim"]\n#[cfg(test)]\npub(crate) mod a { mod b; }'):
        assert MODULE_FOLDER.search(text), text
    for text in ('#[cfg(test)]\n#[path = "cases.rs"]\nmod cases;\nmod a { fn b() {} }', '#![forbid(unsafe_code)]'):
        assert not MODULE_FOLDER.search(text), text


def test_the_rule_refuses_what_it_names_and_not_its_neighbours():
    for text in ("use std::fs;", "use std::{fmt::Write as _, fs, io};",
                 "use std::{\n    fmt,\n    process::Command,\n};", "use std::{fs, path::Path};",
                 "use std::{io::{self, Read}, fmt};", "use std::io::*;", "use std::*;", "use std as s;",
                 "use std::io as files;", "use std::{io::{self as files}};", "std::env::var(name)",
                 "::std::net::lookup()",
                 "std::io::stdin()", "io::stdin()", "std::path::Path::new(name).exists()", "use std::os::unix::net;",
                 "std::time::SystemTime::now()", "use std::sync::Mutex;", 'let a = "http://x"; std::fs::read(a)',
                 "let quote = '\"'; std::fs::read(a); let other = '\"';", 'r#"a " b"#; std::fs::read(a)',
                 'concat!("x/", env!("CARGO_PKG_VERSION"))', 'option_env!("HOME")', 'include!("../x.rs");',
                 'const HELP: &str = include_str!("../../shim/src/cli_help.txt");',
                 "matches!(c, '\\''|'\"' if ok); std::fs::read(a); let b = '\"';",
                 'println!("{x}")', '#[cfg(feature = "x")]', '#[cfg(any(test, feature = "x"))]',
                 '#[cfg_attr(test, path = "x.rs")]', 'mod a {\n    #![path = "../../shim/src/a.rs"]\n}',
                 '#[path = "../native_provision.rs"]\npub mod native_provision;'):
        assert outside(text), text
    for text in ("use std::{fmt::Write as _, io};", "use std::io::{self, Error};", 'io::Error::other("std::fs")',
                 "use std::fmt::{self, Write};", "use std::sync::LazyLock;",
                 "// std::fs is not for this library", "/* env!(x) */", 'r"//" + "std::env"', "if a != b {}",
                 "#[cfg(test)]\nmod tests {}",
                 '#[cfg(test)]\n// The cases.\n#[path = "../float_repr_cases.rs"]\nmod cases;',
                 "#![forbid(unsafe_code)]", "fn a<'a>(b: &'a str) -> &'a str { b }"):
        assert outside(text) is None, text


def test_both_programs_take_the_library_as_the_workspace_declares_it():
    workspace = tomllib.loads((ROOT / "rust/Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    assert workspace["dependencies"]["pseudolife-shared"] == {"path": "shared"}
    for crate in ("daemon", "shim"):
        manifest = tomllib.loads((ROOT / f"rust/{crate}/Cargo.toml").read_text(encoding="utf-8"))
        assert manifest["dependencies"]["pseudolife-shared"] == {"workspace": True}
