"""The dep-info check (ops/codeql_depinfo.py): no file a test-only glob
matches is read by the compiler for a non-test Rust unit.

Every case feeds the check synthetic cargo messages and dep-info through a
fake file system, in POSIX and Windows spellings, and spawns nothing. The
last cases pin the CI steps that run it.
"""

from __future__ import annotations

import importlib.util
import json
import ntpath
import posixpath
import re
import sys
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]


def _load():
    spec = importlib.util.spec_from_file_location(
        "codeql_depinfo_under_test", ROOT / "ops" / "codeql_depinfo.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


dep = _load()
GLOBS = dep.reader.load_definition((ROOT / ".github/codeql/test-only-paths.json").read_text(encoding="utf-8"))
HASH = "0123456789abcdef"
HASH2 = "fedcba9876543210"


class FakeFS(dep.FileSystem):
    def __init__(self, fl, files=None, links=None, dirs=()):
        self.fl = fl
        self.files = {fl.normpath(k): v for k, v in (files or {}).items()}
        self.links = {fl.fold(fl.normpath(k)): fl.normpath(v) for k, v in (links or {}).items()}
        self.dirs = {fl.fold(fl.normpath(d)) for d in dirs}

    def _key(self, path):
        return self.fl.fold(self.fl.normpath(path))

    def read_text(self, path):
        want = self._key(path)
        return next((v for k, v in self.files.items() if self.fl.fold(k) == want), None)

    def realpath(self, path):
        return self.links.get(self._key(path), self.fl.normpath(path))

    def is_file(self, path):
        want = self._key(path)
        return any(self.fl.fold(k) == want for k in self.files)

    def is_dir(self, path):
        return self._key(path) in self.dirs


POSIX = dep.Flavour(windows=False, casefold=False)
WINDOWS = dep.Flavour(windows=True, casefold=True)


def esc(path):
    return path.replace(" ", "\\ ")


def rustc_d(targets, deps, env=True):
    lines = [f"{esc(t)}: {' '.join(esc(d) for d in deps)}" for t in targets]
    lines.append("")
    lines += [f"{esc(d)}:" for d in deps]
    if env:
        lines += ["", "# env-dep:CARGO_PKG_NAME=pseudolife-stdio"]
    return "\n".join(lines) + "\n"


TRACKED = ["rust/shim/Cargo.toml", "rust/shim/src/lib.rs", "rust/shim/src/main.rs",
           "rust/shim/src/a.rs", "rust/shim/src/a_tests.rs", "rust/shim/src/cli/tests.rs",
           "rust/shim/tests/it.rs", "rust/shim/tests/data/blob.json", "rust/shim/build.rs",
           "rust/shim/src/with space.rs", "rust/fixtures/Cargo.toml", "rust/fixtures/lib.rs",
           "tests/test_thing.py"]


class World:
    """A repository at /w/repo (or C:\\w\\repo) with its workspace in rust/."""

    def __init__(self, fl=POSIX):
        self.fl = fl
        self.repo = "C:\\w\\repo" if fl.windows else "/w/repo"
        j = fl.join
        self.ws = j(self.repo, "rust")
        self.deps = j(self.ws, "target", "debug", "deps")
        self.build = j(self.ws, "target", "debug", "build")
        self.files = {j(self.repo, *p.split("/")): "" for p in TRACKED}
        self.links, self.dirs = {}, set()
        self.messages = []
        self.tracked = list(TRACKED)

    def p(self, rel):
        return self.fl.join(self.repo, *rel.split("/"))

    def rel_ws(self, rel):
        """A rustc-style entry relative to the workspace root."""
        return rel.replace("/", self.fl.sep)

    def unit(self, kind="lib", name="pseudolife_stdio", test=False, src="rust/shim/src/lib.rs",
             deps=None, depinfo=None, package="pseudolife-stdio", h=HASH, local=True):
        artifact = self.fl.join(self.deps, f"lib{name}-{h}.rmeta")
        d_path = self.fl.join(self.deps, f"{name.replace('-', '_')}-{h}.d")
        if deps is None:
            deps = [self.rel_ws(src.removeprefix("rust/"))]
        if depinfo is None:
            depinfo = rustc_d([d_path, artifact], deps)
        if depinfo is not False:
            self.files[d_path] = depinfo
        pid = (f"path+file://{self.ws}/shim#{package}@0.28.0" if local
               else f"registry+https://github.com/rust-lang/crates.io-index#{package}@1.0.0")
        self.messages.append({
            "reason": "compiler-artifact", "package_id": pid,
            "manifest_path": self.p("rust/shim/Cargo.toml"),
            "target": {"kind": [kind] if isinstance(kind, str) else kind, "name": name,
                       "src_path": self.p(src)},
            "profile": {"test": test}, "filenames": [artifact], "fresh": True})
        return d_path

    def build_script(self, deps=None, output="", package="pseudolife-stdio"):
        folder = self.fl.join(self.build, f"{package}-{HASH}")
        exe = ".exe" if self.fl.windows else ""
        d_path = self.fl.join(folder, f"build_script_build-{HASH}.d")
        target = self.fl.join(folder, f"build_script_build-{HASH}{exe}")
        self.files[d_path] = rustc_d([target, d_path], deps or [self.rel_ws("shim/build.rs")])
        pid = f"path+file://{self.ws}/shim#{package}@0.28.0"
        self.messages.append({
            "reason": "compiler-artifact", "package_id": pid,
            "manifest_path": self.p("rust/shim/Cargo.toml"),
            "target": {"kind": ["custom-build"], "name": "build-script-build",
                       "src_path": self.p("rust/shim/build.rs")},
            "profile": {"test": False}, "filenames": [self.fl.join(folder, f"build-script-build{exe}")],
            "fresh": True})
        out_parent = self.fl.join(self.build, f"{package}-{HASH2}")
        out_dir = self.fl.join(out_parent, "out")
        self.files[self.fl.join(out_parent, "output")] = output
        self.messages.append({"reason": "build-script-executed", "package_id": pid,
                              "out_dir": out_dir})
        return out_dir

    def run(self, expect=("pseudolife-stdio",), finished=True):
        messages = self.messages + ([{"reason": "build-finished", "success": True}] if finished else [])
        metadata = {"workspace_root": self.ws,
                    "packages": [{"id": f"path+file://{self.ws}/shim#pseudolife-stdio@0.28.0",
                                  "manifest_path": self.p("rust/shim/Cargo.toml")}]}
        fs = FakeFS(self.fl, self.files, self.links, self.dirs)
        return dep.check(messages, metadata=metadata, repo_root=self.repo, tracked=self.tracked,
                         globs=GLOBS, expect=list(expect), fl=self.fl, fs=fs)


FLAVOURS = pytest.mark.parametrize("fl", [POSIX, WINDOWS], ids=["posix", "windows"])


# --- verdicts -------------------------------------------------------------------

@FLAVOURS
def test_a_non_test_unit_reading_only_production_files_passes(fl):
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/src/a.rs")])
    report = w.run()
    assert report.problems == []
    assert report.non_test_units == 1
    assert report.repo_files == {"rust/shim/src/lib.rs", "rust/shim/src/a.rs"}


@FLAVOURS
@pytest.mark.parametrize("listed, file", [
    ("shim/src/a_tests.rs", "rust/shim/src/a_tests.rs"),
    ("shim/src/cli/tests.rs", "rust/shim/src/cli/tests.rs"),
    ("shim/src/../tests/data/blob.json", "rust/shim/tests/data/blob.json"),
    ("shim/src/../../tests/test_thing.py", "tests/test_thing.py"),
])
def test_a_non_test_unit_reading_a_test_only_file_fails(fl, listed, file):
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws(listed)])
    problems = w.run().problems
    assert len(problems) == 1 and file in problems[0] and "pseudolife-stdio lib" in problems[0]


def test_windows_mixed_separators_and_dot_dot_are_resolved_as_rustc_wrote_them():
    # Measured: rustc joins `include!` and `#[path]` arguments onto the
    # including file's folder as written, e.g. `shim\src\../tests/x`.
    w = World(WINDOWS)
    w.unit(deps=["shim\\src\\lib.rs", "shim\\src\\../tests/data/blob.json"])
    assert "rust/shim/tests/data/blob.json" in w.run().problems[0]


def test_windows_case_differences_map_to_the_tracked_spelling():
    w = World(WINDOWS)
    w.unit(deps=["shim\\src\\lib.rs", "SHIM\\Src\\A_Tests.RS"])
    assert "rust/shim/src/a_tests.rs" in w.run().problems[0]


def test_an_absolute_windows_drive_path_and_a_verbatim_prefix_are_placed():
    w = World(WINDOWS)
    w.unit(deps=["shim\\src\\lib.rs", "C:\\w\\repo\\rust\\shim\\src\\a.rs",
                 "\\\\?\\C:\\w\\repo\\rust\\shim\\src\\a_tests.rs"])
    report = w.run()
    assert len(report.problems) == 1 and "rust/shim/src/a_tests.rs" in report.problems[0]
    assert "rust/shim/src/a.rs" in report.repo_files


@FLAVOURS
def test_an_escaped_space_is_part_of_the_path(fl):
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/src/with space.rs")])
    report = w.run()
    assert report.problems == [] and "rust/shim/src/with space.rs" in report.repo_files


@FLAVOURS
@pytest.mark.parametrize("kind", ["lib", "bin", "proc-macro", "test"])
def test_a_test_unit_may_read_test_only_files(fl, kind):
    w = World(fl)
    w.unit()
    w.unit(kind=kind, name="it", test=True, src="rust/shim/tests/it.rs", h=HASH2,
           deps=[w.rel_ws("shim/tests/it.rs"), w.rel_ws("shim/src/a_tests.rs")])
    report = w.run()
    assert report.problems == [] and report.test_units == 1


@FLAVOURS
def test_build_script_output_included_by_a_non_test_unit_is_accepted(fl):
    # rust/extractor_harness/fixtures/lib.rs:
    # include_bytes!(concat!(env!("OUT_DIR"), "/stub.bin"))
    w = World(fl)
    out_dir = w.build_script()
    stub = fl.join(out_dir, "stub.bin")
    w.files[stub] = ""
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), stub])
    report = w.run()
    assert report.problems == [] and len(report.build_outputs) == 1


@FLAVOURS
def test_files_outside_the_repository_are_not_checked(fl):
    w = World(fl)
    registry = ("C:\\cargo\\registry\\src\\serde-1.0\\src\\tests.rs" if fl.windows
                else "/home/u/.cargo/registry/src/serde-1.0/src/tests.rs")
    w.files[registry] = ""
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), registry])
    report = w.run()
    assert report.problems == [] and report.outside == 1


def test_a_third_party_unit_is_not_read():
    w = World()
    w.unit()
    w.unit(name="serde", local=False, depinfo=False, package="serde")
    report = w.run()
    assert report.problems == [] and report.third_party_units == 1


def test_a_tracked_link_into_a_test_only_file_fails_and_so_does_a_test_only_name():
    w = World()
    w.links[w.p("rust/shim/src/a.rs")] = w.p("rust/shim/src/a_tests.rs")
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/src/a.rs")])
    assert "rust/shim/src/a_tests.rs" in w.run().problems[0]
    w = World()
    w.links[w.p("rust/shim/src/cli/tests.rs")] = w.p("rust/shim/src/a.rs")
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/src/cli/tests.rs")])
    assert "rust/shim/src/cli/tests.rs" in w.run().problems[0]


@FLAVOURS
def test_a_build_script_declaring_a_test_only_file_fails(fl):
    w = World(fl)
    w.build_script(output="cargo:rerun-if-changed=src/a.rs\n"
                          "cargo::rerun-if-changed=tests/data/blob.json\n"
                          "cargo:rustc-cfg=x\n")
    w.unit()
    problems = w.run().problems
    assert len(problems) == 1 and "rust/shim/tests/data/blob.json" in problems[0]
    assert "build script" in problems[0]


def test_a_build_script_declaring_a_folder_is_not_judged():
    w = World()
    w.dirs.add(w.p("rust/shim/tests"))
    w.build_script(output="cargo:rerun-if-changed=tests\n")
    w.unit()
    assert w.run().problems == []


@FLAVOURS
def test_the_build_scripts_own_compilation_is_a_non_test_unit(fl):
    w = World(fl)
    w.build_script(deps=[w.rel_ws("shim/build.rs"), w.rel_ws("shim/src/a_tests.rs")])
    w.unit()
    problems = w.run().problems
    assert len(problems) == 1 and "custom-build" in problems[0]


@FLAVOURS
def test_cargos_one_rule_dep_info_beside_an_uplifted_binary_is_read(fl):
    # `cargo build` lists a bin by its uplifted name only; cargo writes its
    # own one-rule dep-info beside it, absolute paths, rewritten every run.
    w = World(fl)
    folder = fl.join(w.ws, "target", "release")
    exe = fl.join(folder, "pseudolife-stdio" + (".exe" if fl.windows else ""))
    pdb = [fl.join(folder, "pseudolife_stdio.pdb")] if fl.windows else []
    deps = [w.p("rust/shim/src/main.rs"), w.p("rust/shim/src/a_tests.rs")]
    w.files[fl.join(folder, "pseudolife-stdio.d")] = f"{exe}: {' '.join(deps)}\n"
    w.messages.append({"reason": "compiler-artifact",
                       "package_id": f"path+file://{w.ws}/shim#pseudolife-stdio@0.28.0",
                       "manifest_path": w.p("rust/shim/Cargo.toml"),
                       "target": {"kind": ["bin"], "name": "pseudolife-stdio",
                                  "src_path": w.p("rust/shim/src/main.rs")},
                       "profile": {"test": False}, "filenames": [exe, *pdb], "fresh": True})
    problems = w.run().problems
    assert len(problems) == 1 and "rust/shim/src/a_tests.rs" in problems[0]


# --- refusals: never a pass ------------------------------------------------------

def refused(w, match, **kw):
    with pytest.raises(dep.Refusal, match=match):
        w.run(**kw)


@FLAVOURS
def test_a_unit_without_its_dep_info_is_refused(fl):
    w = World(fl)
    w.unit(depinfo=False)
    refused(w, "no dep-info naming its artifacts")


@FLAVOURS
def test_dep_info_for_another_artifact_is_not_this_units(fl):
    w = World(fl)
    w.unit(depinfo=rustc_d([fl.join(w.deps, "libother-0000000000000000.rmeta")],
                           [w.rel_ws("shim/src/lib.rs")]))
    refused(w, "no dep-info naming its artifacts")


@pytest.mark.parametrize("text, match", [
    ("", "names no dependencies"),
    ("\n# env-dep:X=1\n", "names no dependencies"),
    ("# checksum:abc\n", "comment this check does not know"),
    ("a.rmeta: x.rs\r\nx.rs:\r\n", "carriage return"),
    ("a.rmeta x.rs\n", "not `target: dependencies`"),
    ("a.rmeta:  x.rs\n\nx.rs:\n", "empty word"),
    ("a.rmeta: x.rs \n\nx.rs:\n", "ends with a space"),
    ("a.rmeta: x.rs y:\n", "ending in `:`"),
    ("a.rmeta: x.rs\nb.d: y.rs\n\nx.rs:\n", "different dependencies"),
    ("a.rmeta: x\\ y.rs\n\nx.rs:\ny.rs:\n", "disagree"),
    ("a.rmeta: x.rs\nb.d: x.rs\n", "several rules"),
])
def test_dep_info_this_check_cannot_parse_is_refused(text, match):
    with pytest.raises(dep.Refusal, match=match):
        dep.parse_depinfo(text)


def test_an_unparseable_dep_info_of_a_unit_refuses_the_run():
    w = World()
    w.unit(depinfo="# checksum:abc\n")
    refused(w, "comment")


@FLAVOURS
def test_no_non_test_unit_is_refused(fl):
    w = World(fl)
    w.unit(test=True)
    refused(w, "no non-test unit")


@FLAVOURS
def test_an_expected_package_with_no_non_test_unit_is_refused(fl):
    w = World(fl)
    w.unit()
    refused(w, "pseudolife-daemon", expect=("pseudolife-stdio", "pseudolife-daemon"))


@pytest.mark.parametrize("kind, test, match", [
    (["bench"], True, "does not classify"),
    (["example"], False, "does not classify"),
    (["test"], False, "not compiled as a test"),
    (["custom-build"], True, "build script compiled as a test"),
    (["lib", "bin"], False, "not one this check classifies"),
    (["weird"], False, "not one this check classifies"),
    ([], False, "unreadable"),
    (["lib"], None, "unreadable"),
])
def test_a_unit_this_check_cannot_classify_is_refused(kind, test, match):
    w = World()
    w.unit()
    w.unit(h=HASH2)
    w.messages[-1]["target"]["kind"] = kind
    w.messages[-1]["profile"]["test"] = test
    refused(w, match)


def test_an_unknown_package_source_or_message_is_refused():
    w = World()
    w.unit()
    w.messages[-1]["package_id"] = "ssh+file:///x#y@1"
    refused(w, "neither a local path")
    w = World()
    w.unit()
    w.messages.append({"reason": "timing-info"})
    refused(w, "timing-info")


@pytest.mark.parametrize("finished", [False, "failed"])
def test_a_build_that_did_not_finish_successfully_is_refused(finished):
    w = World()
    w.unit()
    if finished == "failed":
        w.messages.append({"reason": "build-finished", "success": False})
    refused(w, "one successful build", finished=False)


@FLAVOURS
def test_a_listed_file_that_does_not_exist_is_refused(fl):
    # A wrong base for relative paths shows up here rather than as a pass.
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/src/gone.rs")])
    refused(w, "not a file here")


@FLAVOURS
def test_dep_info_that_does_not_name_the_crate_root_is_refused(fl):
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/a.rs")])
    refused(w, "does not name its crate root")


@FLAVOURS
def test_an_untracked_file_in_the_repository_is_refused(fl):
    w = World(fl)
    w.build_script()
    stray = fl.join(w.ws, "target", "debug", "build", "other-1111111111111111", "out", "x.rs")
    w.files[stray] = ""
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), stray])
    refused(w, "neither a tracked file nor build-script output")


def test_tracked_paths_that_differ_only_in_case_are_refused_where_case_folds():
    w = World(WINDOWS)
    w.tracked.append("rust/shim/src/A.rs")
    w.unit()
    refused(w, "differ only in case")


@pytest.mark.parametrize("path, match", [
    ("\\\\server\\share\\x.rs", "device or UNC"),
    ("\\x.rs", "rooted without a drive"),
    ("C:x.rs", "drive-relative"),
])
def test_windows_paths_this_check_does_not_place_are_refused(path, match):
    w = World(WINDOWS)
    w.unit(deps=["shim\\src\\lib.rs", path])
    refused(w, match)


def test_a_posix_path_holding_a_backslash_is_refused():
    w = World()
    w.unit(deps=["shim/src/lib.rs", "shim/src\\a.rs"])
    refused(w, "backslash")


def test_a_missing_build_script_output_record_is_refused():
    w = World()
    w.build_script()
    del w.files[w.fl.join(w.build, f"pseudolife-stdio-{HASH2}", "output")]
    w.unit()
    refused(w, "output .* is missing")


# --- the command line -----------------------------------------------------------

class _Run:
    def __init__(self, stdout=b"", returncode=0):
        self.stdout, self.returncode = stdout, returncode


def _fake_subprocess(monkeypatch, repo, messages, metadata, tracked, calls):
    def run(cmd, **kw):
        calls.append(cmd)
        if cmd[:2] == ["git", "rev-parse"]:
            return _Run(f"{repo}\n".encode())
        if cmd[:2] == ["git", "ls-files"]:
            return _Run("\0".join(tracked).encode())
        if cmd[:2] == ["cargo", "metadata"]:
            return _Run(json.dumps(metadata).encode())
        return _Run("\n".join(json.dumps(m) for m in messages).encode())
    monkeypatch.setattr(dep.subprocess, "run", run)


def _real_tree(tmp_path, extra_dep=None, definition=None):
    """A real directory tree, so the command line's own file system runs."""
    repo = tmp_path / "repo"
    for rel in ["rust/shim/src/lib.rs", "rust/shim/src/a_tests.rs", "rust/shim/Cargo.toml"]:
        (repo / rel).parent.mkdir(parents=True, exist_ok=True)
        (repo / rel).write_text("")
    (repo / ".github/codeql").mkdir(parents=True)
    (repo / ".github/codeql/test-only-paths.json").write_text(
        definition or (ROOT / ".github/codeql/test-only-paths.json").read_text(encoding="utf-8"))
    deps_dir = repo / "rust/target/debug/deps"
    deps_dir.mkdir(parents=True)
    artifact = deps_dir / f"libpseudolife_stdio-{HASH}.rmeta"
    listed = [str(Path("shim/src/lib.rs"))] + ([str(Path(extra_dep))] if extra_dep else [])
    (deps_dir / f"pseudolife_stdio-{HASH}.d").write_text(rustc_d([str(artifact)], listed))
    ws = repo / "rust"
    pid = f"path+file://{ws.as_posix()}/shim#pseudolife-stdio@0.28.0"
    messages = [{"reason": "compiler-artifact", "package_id": pid,
                 "manifest_path": str(ws / "shim/Cargo.toml"),
                 "target": {"kind": ["lib"], "name": "pseudolife_stdio",
                            "src_path": str(ws / "shim/src/lib.rs")},
                 "profile": {"test": False}, "filenames": [str(artifact)], "fresh": True},
                {"reason": "build-finished", "success": True}]
    metadata = {"workspace_root": str(ws), "packages": [{"id": pid, "manifest_path": str(ws / "shim/Cargo.toml")}]}
    tracked = ["rust/shim/src/lib.rs", "rust/shim/src/a_tests.rs", "rust/shim/Cargo.toml",
               ".github/codeql/test-only-paths.json"]
    return repo, messages, metadata, tracked


@pytest.mark.parametrize("extra, code", [(None, 0), ("shim/src/a_tests.rs", 1)])
def test_the_command_line_reruns_the_steps_command_and_judges_it(tmp_path, monkeypatch, capsys, extra, code):
    repo, messages, metadata, tracked = _real_tree(tmp_path, extra)
    calls = []
    _fake_subprocess(monkeypatch, repo.as_posix(), messages, metadata, tracked, calls)
    assert dep.main(["--expect", "pseudolife-stdio", "--", "cargo", "check", "--locked",
                     "--all-targets"]) == code
    assert calls[0] == ["cargo", "check", "--locked", "--all-targets", "--message-format=json"]
    err = capsys.readouterr().err
    assert ("rust/shim/src/a_tests.rs" in err) == (code == 1)


def test_the_command_line_refuses_a_definition_it_cannot_load(tmp_path, monkeypatch, capsys):
    repo, messages, metadata, tracked = _real_tree(tmp_path, definition='{"schema": 2}')
    _fake_subprocess(monkeypatch, repo.as_posix(), messages, metadata, tracked, [])
    assert dep.main(["--expect", "pseudolife-stdio", "--", "cargo", "check"]) == 2
    assert "REFUSED" in capsys.readouterr().err


def test_the_command_line_refuses_a_failed_cargo_run(tmp_path, monkeypatch, capsys):
    monkeypatch.setattr(dep.subprocess, "run", lambda cmd, **kw: _Run(returncode=101))
    assert dep.main(["--expect", "x", "--", "cargo", "build", "-p", "x"]) == 2
    assert "exited 101" in capsys.readouterr().err


@pytest.mark.parametrize("argv", [["--expect", "x", "--", "cargo", "test"],
                                  ["--expect", "x", "--", "cargo", "check", "--message-format=short"],
                                  ["--expect", "x", "--", "rustc", "check"]])
def test_the_command_line_takes_only_a_cargo_check_or_build(argv):
    with pytest.raises(SystemExit):
        dep.main(argv)


# --- where CI runs it -----------------------------------------------------------

def _jobs(workflow):
    return yaml.safe_load((ROOT / ".github/workflows" / workflow).read_text(encoding="utf-8"))["jobs"]


PREFIX = "python ../ops/codeql_depinfo.py --expect "

# Every compile a batch runs, by job and step, and the check step that reruns
# it. A compile step with no check is listed with the configuration that
# covers it: the same features, profile and target as a checked step.
CHECKED = {
    ("rust.yml", "rust", "Check all targets"):
        ("pseudolife-stdio,pseudolife-daemon,pseudolife-extractor-fixtures", "check_all"),
    ("rust.yml", "rust", "Check write-path harness targets"):
        ("pseudolife-daemon", "check_harness"),
    ("rust.yml", "rust", "Check all targets without default features"):
        ("pseudolife-stdio,pseudolife-extractor-fixtures", "check_no_default"),
    ("rust.yml", "candidate", "Build candidate"): ("pseudolife-stdio,pseudolife-daemon", None),
    ("rust.yml", "candidate-harness", "Build embedding candidate"): ("pseudolife-daemon", None),
    ("rust.yml", "stress-candidate", "Build candidate"): ("pseudolife-stdio,pseudolife-daemon", None),
    ("rust.yml", "stress-candidate-harness", "Build embedding candidate"): ("pseudolife-daemon", None),
    ("ci.yml", "test-lite-macos", "Build the native client the installer tests run"):
        ("pseudolife-stdio", None),
}
ALL = "Check all targets"
NO_DEFAULT = "Check all targets without default features"
COVERED = {
    ("rust.yml", "rust", "Clippy"):
        ("cargo clippy --locked --all-targets -j 4 -- -D warnings", ALL),
    ("rust.yml", "rust", "Provision the pinned PDFium library for the PDF tests"):
        ("cargo run --locked -p pseudolife-daemon -j 4 -- provision pdfium", ALL),
    ("rust.yml", "rust", "Build the selected PR precheck candidate"):
        ("cargo build --locked -p pseudolife-stdio -j 4", ALL),
    ("rust.yml", "rust", "Nextest"):
        ("cargo nextest run --locked --all-targets --profile ci -j 4", ALL),
    ("rust.yml", "rust", "Clippy without default features"):
        ("cargo clippy --locked --all-targets --no-default-features -p pseudolife-stdio -j 4 -- -D warnings",
         NO_DEFAULT),
    ("rust.yml", "rust", "Nextest without default features"):
        ("cargo nextest run --locked --no-default-features -p pseudolife-stdio --lib --test 'board_*' "
         "--test board_without_delivery --profile ci -j 4 -E 'test(/^board::/) | binary(/^board_/)' "
         "--no-tests fail", NO_DEFAULT),
    # The rust job's own OSes (ubuntu-latest, windows-latest) run "Check all targets".
    ("ci.yml", "test", "Build the native client the installer tests run"):
        ("cargo build --locked -p pseudolife-stdio -j 4", ALL),
    ("ci.yml", "test-lite-windows", "Build the native client the installer tests run"):
        ("cargo build --locked -p pseudolife-stdio -j 4", ALL),
    ("ci.yml", "test-windows-nightly", "Build the native client the installer tests run"):
        ("cargo build --locked -p pseudolife-stdio -j 4", ALL),
}
COMPILE = re.compile(r"\bcargo (?:check|build|clippy|nextest|run|test|rustc|doc)\b")


def _cargo_lines(run):
    return [line.strip() for line in run.splitlines() if COMPILE.search(line)]


def _cargo_line(run):
    lines = _cargo_lines(run)
    assert len(lines) == 1, run
    return lines[0]


@pytest.mark.parametrize("key", sorted(CHECKED))
def test_each_batch_compile_is_rerun_by_the_check_right_after_it(key):
    workflow, job_name, step_name = key
    expect, step_id = CHECKED[key]
    steps = _jobs(workflow)[job_name]["steps"]
    names = [s.get("name") for s in steps]
    i = names.index(step_name)
    compile_step, check_step = steps[i], steps[i + 1]
    if step_id:
        assert compile_step.get("id") == step_id
    command = _cargo_line(compile_step["run"])
    assert command.startswith(("cargo check ", "cargo build "))
    assert check_step["run"].strip() == f"{PREFIX}{expect} -- {command}"
    assert check_step.get("name") == "Check no test-only file is compiled into non-test code"
    assert "continue-on-error" not in check_step and "shell" not in check_step
    if workflow == "ci.yml":
        assert check_step.get("working-directory") == "rust"
    else:
        assert _jobs(workflow)[job_name]["defaults"]["run"]["working-directory"] == "rust"
        assert "working-directory" not in check_step
    if step_id:
        assert check_step["if"] == f"${{{{ !cancelled() && steps.{step_id}.outcome == 'success' }}}}"
    else:
        assert "if" not in check_step


def test_every_cargo_compile_in_ci_is_checked_or_covered():
    # A new compile step fails here until someone decides whether its
    # configuration (features, profile, target, OS) is one the check sees.
    found = set()
    for workflow in ("rust.yml", "ci.yml"):
        for job_name, job in _jobs(workflow).items():
            for step in job.get("steps", []):
                run = step.get("run", "")
                if PREFIX in run or not _cargo_lines(run):
                    continue
                key = (workflow, job_name, step.get("name"))
                found.add(key)
                assert key in CHECKED or key in COVERED, key
    assert found == set(CHECKED) | set(COVERED)


@pytest.mark.parametrize("key", sorted(COVERED))
def test_a_covered_compile_is_the_configuration_a_checked_step_sees(key):
    # Same features, profile and target as the named check step on the
    # same OSes; pinned, so a change to either comes back here.
    workflow, job_name, step_name = key
    line, by = COVERED[key]
    step = next(s for s in _jobs(workflow)[job_name]["steps"] if s.get("name") == step_name)
    assert _cargo_line(step["run"]) == line
    assert ("rust.yml", "rust", by) in CHECKED


def test_the_check_runs_on_every_os_the_rust_jobs_build():
    jobs = _jobs("rust.yml")
    for name in ("rust", "candidate", "candidate-harness"):
        assert jobs[name]["strategy"]["matrix"]["os"] == ["ubuntu-latest", "windows-latest"], name
    assert _jobs("ci.yml")["test-lite-macos"]["runs-on"] == "macos-latest"
