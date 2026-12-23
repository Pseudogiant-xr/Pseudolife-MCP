"""The rules of rust/shared, the library the daemon and the client share.

It has no features and adds none to its dependencies: the check that no
test-only file reaches a product build (tests/test_codeql_depinfo.py) treats
a build of one program as the same library a build of both compiles. It
never reads its version, which a release cut does not move. And it stays
functions and tables, so neither program's settings can hide in it.
"""
from pathlib import Path
import re
import tomllib

ROOT = Path(__file__).resolve().parents[2]
LIBRARY = ROOT / "rust/shared"
# What the library may not reach: its own version, and the world outside.
OUTSIDE = re.compile(r"CARGO_PKG_|\benv!|\boption_env!|\bcfg!?\(\s*feature|"
                     r"\bstd::(?:env|fs|net|process|thread)\b|\btokio\b|\bunsafe\s*(?:\{|fn|impl|extern)")


def outside(text):
    """The first thing in the source that the library may not use, or None."""
    code = "\n".join(line.split("//", 1)[0] for line in text.splitlines())
    found = OUTSIDE.search(code)
    return found and found[0]


def test_the_library_has_no_features_and_adds_none():
    manifest = tomllib.loads((LIBRARY / "Cargo.toml").read_text(encoding="utf-8"))
    assert "features" not in manifest and "target" not in manifest
    assert "build-dependencies" not in manifest and "dev-dependencies" not in manifest
    assert manifest["dependencies"] and all(
        value == {"workspace": True} for value in manifest["dependencies"].values())
    assert manifest["package"]["version"] == "0.1.0"


def test_the_library_is_functions_and_tables():
    sources = sorted((LIBRARY / "src").rglob("*.rs"))
    assert LIBRARY / "src/lib.rs" in sources
    assert {str(path.relative_to(LIBRARY)): outside(path.read_text(encoding="utf-8")) for path in sources
            if outside(path.read_text(encoding="utf-8"))} == {}
    assert "#![forbid(unsafe_code)]" in (LIBRARY / "src/lib.rs").read_text(encoding="utf-8")


def test_the_rule_refuses_what_it_names_and_not_its_neighbours():
    for text in ('concat!("x/", env!("CARGO_PKG_VERSION"))', "use std::fs;", "std::env::var(name)",
                 '#[cfg(feature = "x")]', "tokio::spawn(work)", "unsafe { read() }"):
        assert outside(text), text
    for text in ("use std::fmt::Write;", "// std::fs is not for this library", "#[cfg(test)]",
                 "#![forbid(unsafe_code)]", "use std::sync::LazyLock;"):
        assert outside(text) is None, text


def test_both_programs_take_the_library_as_the_workspace_declares_it():
    workspace = tomllib.loads((ROOT / "rust/Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    assert workspace["dependencies"]["pseudolife-shared"] == {"path": "shared"}
    for crate in ("daemon", "shim"):
        manifest = tomllib.loads((ROOT / f"rust/{crate}/Cargo.toml").read_text(encoding="utf-8"))
        assert manifest["dependencies"]["pseudolife-shared"] == {"workspace": True}
