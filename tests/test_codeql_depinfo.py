"""The dep-info check (ops/codeql_depinfo.py): no file a test-only glob
matches is read by the compiler for a non-test Rust unit, and no file in a
folder of test or evaluation data for a shipped one.

Every case feeds the check synthetic cargo messages and dep-info through a
fake file system, in POSIX and Windows spellings, and spawns nothing. The
last cases pin the CI steps that run it.
"""

from __future__ import annotations

import importlib.util
import json
import ntpath
import os
import posixpath
import re
import sys
import tomllib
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
MACOS = dep.Flavour(windows=False, casefold=True)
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
           "tests/test_thing.py",
           "rust/daemon/harness/goldens/recording.json", "rust/daemon/harness/graph_contract.rs",
           "rust/extractor_harness/fixtures/lib.rs", "rust/extractor_harness/stub.rs",
           "rust/shim/src/cli/testdata/stats.json", "evals/prompts/extractor.md"]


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
        self.exceptions = {}
        self.build_name = "linux: cargo check"
        self.target = j(self.ws, "target")
        home = "C:\\cargo" if fl.windows else "/home/u/.cargo"
        self.roots = [j(home, "registry"), j(home, "git"),
                      "C:\\rustup\\toolchain" if fl.windows else "/home/u/.rustup/toolchain"]
        self.packages = {}

    def p(self, rel):
        return self.fl.join(self.repo, *rel.split("/"))

    def rel_ws(self, rel):
        """A rustc-style entry relative to the workspace root."""
        return rel.replace("/", self.fl.sep)

    def local(self, package="pseudolife-stdio", pid=None):
        pid = pid or f"path+file://{self.ws}/shim#{package}@0.28.0"
        self.packages[pid] = {"id": pid, "name": package,
                              "manifest_path": self.p("rust/shim/Cargo.toml")}
        return pid

    def unit(self, kind="lib", name="pseudolife_stdio", test=False, src="rust/shim/src/lib.rs",
             deps=None, depinfo=None, package="pseudolife-stdio", h=HASH, local=True, features=()):
        artifact = self.fl.join(self.deps, f"lib{name}-{h}.rmeta")
        d_path = self.fl.join(self.deps, f"{name.replace('-', '_')}-{h}.d")
        if deps is None:
            deps = [self.rel_ws(src.removeprefix("rust/"))]
        if depinfo is None:
            depinfo = rustc_d([d_path, artifact], deps)
        if depinfo is not False:
            self.files[d_path] = depinfo
        if local:
            pid = self.local(package)
            manifest = self.p("rust/shim/Cargo.toml")
        else:
            pid = f"registry+https://github.com/rust-lang/crates.io-index#{package}@1.0.0"
            manifest = self.fl.join(self.roots[0], "src", f"{package}-1.0.0", "Cargo.toml")
        self.messages.append({
            "reason": "compiler-artifact", "package_id": pid,
            "manifest_path": manifest,
            "target": {"kind": [kind] if isinstance(kind, str) else kind, "name": name,
                       "src_path": self.p(src)},
            "profile": {"test": test}, "features": list(features),
            "filenames": [artifact], "fresh": True})
        return d_path

    def build_script(self, deps=None, output="", package="pseudolife-stdio"):
        folder = self.fl.join(self.build, f"{package}-{HASH}")
        exe = ".exe" if self.fl.windows else ""
        d_path = self.fl.join(folder, f"build_script_build-{HASH}.d")
        target = self.fl.join(folder, f"build_script_build-{HASH}{exe}")
        self.files[d_path] = rustc_d([target, d_path], deps or [self.rel_ws("shim/build.rs")])
        pid = self.local(package)
        self.messages.append({
            "reason": "compiler-artifact", "package_id": pid,
            "manifest_path": self.p("rust/shim/Cargo.toml"),
            "target": {"kind": ["custom-build"], "name": "build-script-build",
                       "src_path": self.p("rust/shim/build.rs")},
            "profile": {"test": False}, "features": [],
            "filenames": [self.fl.join(folder, f"build-script-build{exe}")], "fresh": True})
        out_parent = self.fl.join(self.build, f"{package}-{HASH2}")
        out_dir = self.fl.join(out_parent, "out")
        self.files[self.fl.join(out_parent, "output")] = output
        self.messages.append({"reason": "build-script-executed", "package_id": pid,
                              "out_dir": out_dir})
        return out_dir

    def run(self, expect=("pseudolife-stdio",), finished=True):
        messages = self.messages + ([{"reason": "build-finished", "success": True}] if finished else [])
        metadata = {"workspace_root": self.ws, "target_directory": self.target,
                    "packages": list(self.packages.values())}
        fs = FakeFS(self.fl, self.files, self.links, self.dirs)
        return dep.check(messages, metadata=metadata, repo_root=self.repo, tracked=self.tracked,
                         globs=GLOBS, data_folders=dep.DATA_FOLDERS, exceptions=self.exceptions,
                         build=self.build_name, expect=list(expect), outside_roots=self.roots,
                         fl=self.fl, fs=fs)


FLAVOURS = pytest.mark.parametrize("fl", [POSIX, MACOS, WINDOWS], ids=["posix", "macos", "windows"])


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


@pytest.mark.parametrize("fl", [MACOS, WINDOWS], ids=["macos", "windows"])
def test_case_differences_map_to_the_tracked_spelling_where_case_folds(fl):
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("SHIM/Src/A_Tests.RS")])
    assert "a_tests.rs" in w.run().problems[0].lower()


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
    registry = fl.join(w.roots[0], "src", "serde-1.0", "src", "tests.rs")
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


@FLAVOURS
def test_a_build_script_watching_a_folder_that_holds_test_only_files_fails(fl):
    w = World(fl)
    w.dirs |= {w.p("rust/shim/tests"), w.p("rust/shim/assets")}
    w.build_script(output="cargo:rerun-if-changed=assets\ncargo:rerun-if-changed=src/../tests\n")
    w.unit()
    problems = w.run().problems
    assert len(problems) == 1 and "watches the folder rust/shim/tests" in problems[0]


@FLAVOURS
def test_a_watched_folder_in_cargos_dep_info_is_judged_as_a_folder(fl):
    # Cargo's one-rule dep-info beside an uplifted artifact lists the folders
    # a build script watches; a folder is never "a file that does not exist".
    w = World(fl)
    w.dirs |= {w.p("rust/shim/assets"), w.p("rust/shim/src/cli")}
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/assets")])
    assert w.run().problems == []
    w = World(fl)
    w.dirs |= {w.p("rust/shim/src/cli")}
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/src/cli")])
    assert "rust/shim/src/cli/tests.rs" in w.run().problems[0]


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
                       "package_id": w.local(),
                       "manifest_path": w.p("rust/shim/Cargo.toml"),
                       "target": {"kind": ["bin"], "name": "pseudolife-stdio",
                                  "src_path": w.p("rust/shim/src/main.rs")},
                       "profile": {"test": False}, "features": [],
                       "filenames": [exe, *pdb], "fresh": True})
    problems = w.run().problems
    assert len(problems) == 1 and "rust/shim/src/a_tests.rs" in problems[0]


# --- test and evaluation data in a shipped program ---------------------------------

RECORDING = "rust/daemon/harness/goldens/recording.json"
PROMPT = "evals/prompts/extractor.md"


@FLAVOURS
@pytest.mark.parametrize("file", [RECORDING, PROMPT, "rust/shim/src/cli/testdata/stats.json"])
def test_a_shipped_unit_compiled_from_test_or_evaluation_data_fails(fl, file):
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws(f"shim/src/../../../{file}")])
    report = w.run()
    assert report.problems == [] and len(report.data_problems) == 1
    assert file in report.data_problems[0] and "pseudolife-stdio lib" in report.data_problems[0]


@FLAVOURS
def test_the_same_include_passes_in_a_test_module_and_fails_in_shipped_code(fl):
    # One line of shim/src/a.rs, `include_str!("../../daemon/harness/goldens/recording.json")`:
    # inside its #[cfg(test)] module only the test unit's record lists the file.
    for shipped, problems in ((False, 0), (True, 1)):
        w = World(fl)
        deps = [w.rel_ws("shim/src/lib.rs"), w.rel_ws("shim/src/a.rs")]
        embedded = [*deps, w.rel_ws("shim/src/../../daemon/harness/goldens/recording.json")]
        w.unit(deps=embedded if shipped else deps)
        w.unit(test=True, h=HASH2, deps=embedded)
        report = w.run()
        assert report.test_units == 1 and len(report.data_problems) == problems, shipped


@FLAVOURS
def test_a_file_two_units_of_a_package_read_is_reported_once(fl):
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.p(RECORDING)])
    w.unit(kind="bin", name="main", src="rust/shim/src/main.rs", h=HASH2,
           deps=[w.rel_ws("shim/src/main.rs"), w.p(RECORDING)])
    report = w.run()
    assert report.shipped_units == 2 and len(report.data_problems) == 1


@pytest.mark.parametrize("link, target", [("rust/shim/src/a.rs", RECORDING), (RECORDING, "rust/shim/src/a.rs")],
                         ids=["into-the-folder", "out-of-the-folder"])
def test_a_tracked_link_into_or_out_of_a_data_folder_fails(link, target):
    # A cleanup of the folder deletes the link as surely as the file.
    w = World()
    w.links[w.p(link)] = w.p(target)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.p(link)])
    problems = w.run().data_problems
    assert len(problems) == 1 and RECORDING in problems[0]


@pytest.mark.parametrize("fl", [MACOS, WINDOWS], ids=["macos", "windows"])
def test_a_recording_spelled_in_another_case_is_judged_by_its_tracked_name(fl):
    w = World(fl)
    w.exceptions = {("pseudolife-stdio", PROMPT): dep.DataException("why")}
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.p(RECORDING.upper()), w.p(PROMPT.replace("extractor", "Extractor"))])
    report = w.run()
    assert len(report.data_problems) == 1 and RECORDING in report.data_problems[0]
    assert report.unused_exceptions == []


@FLAVOURS
def test_an_exception_covers_its_own_file_and_package_only(fl):
    w = World(fl)
    w.exceptions = {("pseudolife-stdio", PROMPT): dep.DataException("why")}
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.p(PROMPT)])
    report = w.run()
    assert report.data_problems == report.unused_exceptions == []
    w.unit(package="pseudolife-daemon", name="pseudolife_daemon", h=HASH2,
           deps=[w.rel_ws("shim/src/lib.rs"), w.p(PROMPT)])
    report = w.run()
    assert len(report.data_problems) == 1 and "pseudolife-daemon lib" in report.data_problems[0]


CLIENT, DAEMON = "pseudolife-stdio", "pseudolife-daemon"


def _included(w):
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.p(PROMPT)])


def _not_read(w):
    w.unit()


def _only_tests_read_it(w):
    w.unit()
    w.unit(test=True, h=HASH2, deps=[w.rel_ws("shim/src/lib.rs"), w.p(PROMPT)])


def _a_build_script_declares_it(w):
    w.build_script(output=f"cargo:rerun-if-changed=../../{PROMPT}\n")
    w.unit()


def _a_client_file_compiled_into_the_daemon_reads_it(w):
    w.unit(package=DAEMON, kind="bin", name="daemon", src="rust/shim/src/main.rs",
           deps=[w.rel_ws("shim/src/main.rs"), w.rel_ws("shim/src/a.rs"), w.p(PROMPT)])


def _only_a_harness_program_reads_it(w):
    w.unit(package=DAEMON, kind="bin", name="daemon", src="rust/shim/src/main.rs")
    w.unit(package=DAEMON, kind="bin", name="graph_contract", features=["graph-harness"], h=HASH2,
           src="rust/daemon/harness/graph_contract.rs",
           deps=[w.p("rust/daemon/harness/graph_contract.rs"), w.p(PROMPT)])


@FLAVOURS
@pytest.mark.parametrize("package, world, needed", [
    (CLIENT, _included, True),
    (CLIENT, _a_build_script_declares_it, True),
    (DAEMON, _a_client_file_compiled_into_the_daemon_reads_it, True),
    (CLIENT, _not_read, False),
    (CLIENT, _only_tests_read_it, False),
    (DAEMON, _only_a_harness_program_reads_it, False),
])
def test_an_exception_is_used_exactly_when_the_check_fails_without_it(fl, package, world, needed):
    without, with_it = World(fl), World(fl)
    for w in (without, with_it):
        world(w)
    with_it.exceptions = {(package, PROMPT): dep.DataException("why")}
    assert bool(without.run(expect=(package,)).data_problems) == needed
    report = with_it.run(expect=(package,))
    assert report.data_problems == []
    assert [PROMPT in line and package in line for line in report.unused_exceptions] == ([] if needed else [True])


def test_a_file_only_some_builds_read_is_judged_in_the_build_its_entry_names():
    named = dep.DataException("why", build="win32: cargo check --features x")
    for build, reads, unused in (("win32: cargo check --features x", True, 0),
                                 ("win32: cargo check --features x", False, 1),
                                 # Another feature, then another platform.
                                 ("win32: cargo check", False, 0),
                                 ("linux: cargo check --features x", False, 0)):
        w = World()
        w.build_name, w.exceptions = build, {(CLIENT, PROMPT): named}
        (_included if reads else _not_read)(w)
        report = w.run()
        assert report.data_problems == [] and len(report.unused_exceptions) == unused, (build, reads)


@pytest.mark.parametrize("features, package", [((), CLIENT), (("harness", "mutants"), DAEMON)],
                         ids=["another-package", "nothing-that-ships"])
def test_a_run_that_does_not_build_the_shipped_package_cannot_judge_its_exceptions(features, package):
    # Three of CI's steps build the daemon alone, with harness features.
    w = World()
    w.exceptions = {(DAEMON, PROMPT): dep.DataException("why")}
    w.unit(package=package, features=features)
    assert w.run(expect=(package,)).unused_exceptions == []


@pytest.mark.parametrize("package, kind, features, src, problems", [
    # The daemon as every release builds it, and built with a feature nobody listed.
    ("pseudolife-daemon", "bin", [], "rust/shim/src/main.rs", 1),
    ("pseudolife-daemon", "bin", ["new-feature"], "rust/shim/src/main.rs", 1),
    ("pseudolife-stdio", "lib", ["default", "codex-delivery"], "rust/shim/src/lib.rs", 1),
    # The harness features belong to the daemon; the client's own would be judged.
    ("pseudolife-stdio", "lib", ["harness"], "rust/shim/src/lib.rs", 1),
    ("pseudolife-daemon", "bin", ["harness", "mutants"], "rust/shim/src/main.rs", 0),
    # A test program and a test crate whose own source is in a harness folder.
    ("pseudolife-daemon", "bin", ["graph-harness"], "rust/daemon/harness/graph_contract.rs", 0),
    ("pseudolife-extractor-fixtures", "lib", [], "rust/extractor_harness/fixtures/lib.rs", 0),
])
def test_only_what_ships_is_kept_from_test_data(package, kind, features, src, problems):
    w = World()
    w.unit(kind=kind, name="unit", package=package, features=features, src=src,
           deps=[w.p(src), w.p(RECORDING)])
    report = w.run(expect=(package,))
    assert len(report.data_problems) == problems and report.shipped_units == problems


@pytest.mark.parametrize("features", [None, "harness", [1]])
def test_a_unit_whose_features_are_unreadable_is_refused(features):
    w = World()
    w.unit()
    w.messages[-1]["features"] = features
    refused(w, "features .* unreadable")


@FLAVOURS
def test_a_shipped_build_script_may_not_declare_test_data(fl):
    w = World(fl)
    w.dirs |= {w.p("evals/prompts"), w.p("rust/shim/assets")}
    w.build_script(output="cargo:rerun-if-changed=../daemon/harness/goldens/recording.json\n"
                          "cargo:rerun-if-changed=../../evals/prompts\n"
                          "cargo:rerun-if-changed=assets\n")
    w.unit()
    report = w.run()
    assert report.problems == [] and len(report.data_problems) == 2
    assert RECORDING in report.data_problems[0]
    assert "watches the folder evals/prompts" in report.data_problems[1]


@FLAVOURS
def test_the_extractor_fixtures_build_script_may_declare_its_sources(fl):
    w = World(fl)
    package = "pseudolife-extractor-fixtures"
    w.build_script(output="cargo:rerun-if-changed=../extractor_harness/stub.rs\n", package=package)
    w.unit(package=package, name="fixtures", src="rust/extractor_harness/fixtures/lib.rs")
    report = w.run(expect=(package,))
    assert report.data_problems == [] and report.build_scripts == 1


# Each data folder with a tracked file it must match.
IN_DATA_FOLDERS = {
    "evals/**": "evals/prompts/sonnet_extractor_v5.md",
    "tests/**": "tests/suite_classes.txt",
    "rust/daemon/harness/**": "rust/daemon/harness/queries.json",
    "rust/*_harness/**": "rust/cli_harness/producer_payloads.json",
    "rust/harness_support/**": "rust/harness_support/README.md",
    "rust/ci/**": "rust/ci/harness-test-selections.json",
    "rust/evidence/**": "rust/evidence/wait-mail-ring219.json",
    "docs/evidence/**": "docs/evidence/rust-stream-c-episode-20261009.json",
    "rust/*.json": "rust/lease-policy-cases.json",
    "**/goldens/**": "rust/extractor_harness/goldens/contract.linux.json",
    "**/fixtures/**": "rust/shim/src/setup/codex/fixtures/codex-0.177.1-config-read.json",
    "**/testdata/**": "rust/shim/src/cli/board_audit/testdata/stats.json",
}


def _data_folder(path):
    return dep.reader.matching_glob(dep.DATA_FOLDERS, path)


def test_every_data_folder_is_real_and_says_what_it_holds():
    assert set(IN_DATA_FOLDERS) == {f.glob for f in dep.DATA_FOLDERS}
    for folder in dep.DATA_FOLDERS:
        path = IN_DATA_FOLDERS[folder.glob]
        assert (ROOT / path).is_file() and folder.regex.fullmatch(path), folder.glob
        assert folder.why.strip()


@pytest.mark.parametrize("path", [
    "rust/daemon/src/routes/routes.json", "rust/daemon/src/config_io/config-knobs.json",
    "rust/daemon/src/session_hook/memory-loop-block.txt",
    "rust/daemon/src/session_hook/startup-memory-core.txt",
    "rust/daemon/src/session_hook/onboarding-block.txt",
    "rust/daemon/src/mcp/tools.jsonl", "rust/daemon/pdfium-pin.json", "rust/shared/pg_tls.rs",
    "rust/shim/src/cli/test_login/create_help.txt", "rust/daemon/src/harness_route.rs",
])
def test_product_source_is_in_no_data_folder(path):
    assert (ROOT / path).is_file() and _data_folder(path) is None


def test_a_product_module_may_be_called_evidence():
    # "Evidence" is a product word too (GET /api/graph/proposal-evidence).
    assert _data_folder("rust/daemon/src/evidence/render.rs") is None


def _ci_builds():
    """{the name an exception gives a CI build: the packages it builds}, for
    the checked steps that run on every batch."""
    return {f"{platform}: {command}": set(expect.split(","))
            for (workflow, *rest), (expect, _, command) in CHECKED.items() if workflow != "release.yml"
            for platform in (("darwin",) if (workflow, *rest) == MACOS_CLIENT else ("linux", "win32"))}


def test_every_exception_is_a_real_file_in_a_data_folder_with_a_reason():
    builds = _ci_builds()
    assert "pseudolife-daemon" in builds[f"win32: {ALL_CMD}"] and f"darwin: {MACOS_CLIENT_CMD}" in builds
    for (package, path), exception in dep.SHIPPED_DATA.items():
        assert (ROOT / path).is_file() and _data_folder(path) and exception.why.strip(), (package, path)
        # A build CI does not run would never judge the entry.
        assert exception.build is None or package in builds.get(exception.build, ()), (package, path)


def test_what_never_ships_is_outside_every_release_build():
    # The check skips these units, so a release that built one would hide its
    # test data: no release command names a feature, and no default does.
    dockerfile = COVERED[("ops/Dockerfile.daemon-rust", None, None)][0]
    for command in (RELEASE_CMD, CANDIDATE_CMD, dockerfile):
        assert "features" not in command, command
    manifests = {name: tomllib.loads((ROOT / "rust" / name / "Cargo.toml").read_text(encoding="utf-8"))
                 for name in ("daemon", "shim")}
    packages = {m["package"]["name"]: m for m in manifests.values()}
    for package, feature in dep.NEVER_SHIPS:
        if feature is None:
            assert all(package not in m.get("dependencies", {}) for m in packages.values()), package
            assert any(package in m["dev-dependencies"] for m in packages.values()), package
        else:
            assert feature in packages[package]["features"], feature
            assert feature not in packages[package]["features"].get("default", []), feature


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
    refused(w, "neither a tracked file nor output of one of this run's build scripts")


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


def _fake_subprocess(monkeypatch, repo, messages, metadata, tracked, calls, cwds=None):
    def run(cmd, **kw):
        calls.append(cmd)
        if cwds is not None:
            cwds.append((cmd[0], kw.get("cwd")))
        if cmd[:2] == ["git", "rev-parse"]:
            return _Run(f"{repo}\n".encode())
        if cmd[:2] == ["git", "ls-files"]:
            return _Run("\0".join(tracked).encode())
        if cmd[:2] == ["cargo", "metadata"]:
            return _Run(json.dumps(metadata).encode())
        if cmd == ["rustc", "--print", "sysroot"]:
            return _Run(f"{repo}/../toolchain\n".encode())
        return _Run("\n".join(json.dumps(m) for m in messages).encode())
    monkeypatch.setattr(dep.subprocess, "run", run)


REAL_PROMPTS = tuple(path for _, path in dep.SHIPPED_DATA)


def _real_tree(tmp_path, extra_dep=None, definition=None, prompts=REAL_PROMPTS):
    """A real directory tree, so the command line's own file system runs. Its
    client reads the prompts the check's own list names, as the real one does."""
    repo = tmp_path / "repo"
    for rel in ["rust/shim/src/lib.rs", "rust/shim/src/a_tests.rs", "rust/shim/Cargo.toml",
                RECORDING, *REAL_PROMPTS]:
        (repo / rel).parent.mkdir(parents=True, exist_ok=True)
        (repo / rel).write_text("")
    (repo / ".github/codeql").mkdir(parents=True)
    (repo / ".github/codeql/test-only-paths.json").write_text(
        definition or (ROOT / ".github/codeql/test-only-paths.json").read_text(encoding="utf-8"))
    deps_dir = repo / "rust/target/debug/deps"
    deps_dir.mkdir(parents=True)
    artifact = deps_dir / f"libpseudolife_stdio-{HASH}.rmeta"
    listed = [str(Path("shim/src/lib.rs")), *(str(Path("..") / p) for p in prompts)]
    listed += [str(Path(extra_dep))] if extra_dep else []
    (deps_dir / f"pseudolife_stdio-{HASH}.d").write_text(rustc_d([str(artifact)], listed))
    ws = repo / "rust"
    pid = f"path+file://{ws.as_posix()}/shim#pseudolife-stdio@0.28.0"
    messages = [{"reason": "compiler-artifact", "package_id": pid,
                 "manifest_path": str(ws / "shim/Cargo.toml"),
                 "target": {"kind": ["lib"], "name": "pseudolife_stdio",
                            "src_path": str(ws / "shim/src/lib.rs")},
                 "profile": {"test": False}, "features": ["codex-delivery", "default"],
                 "filenames": [str(artifact)], "fresh": True},
                {"reason": "build-finished", "success": True}]
    metadata = {"workspace_root": str(ws), "target_directory": str(ws / "target"),
                "packages": [{"id": pid, "name": "pseudolife-stdio",
                              "manifest_path": str(ws / "shim/Cargo.toml")}]}
    tracked = ["rust/shim/src/lib.rs", "rust/shim/src/a_tests.rs", "rust/shim/Cargo.toml",
               RECORDING, *REAL_PROMPTS, ".github/codeql/test-only-paths.json"]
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


def test_the_command_line_names_the_shipped_recording_and_the_ways_to_fix_it(tmp_path, monkeypatch, capsys):
    repo, messages, metadata, tracked = _real_tree(tmp_path, "daemon/harness/goldens/recording.json")
    _fake_subprocess(monkeypatch, repo.as_posix(), messages, metadata, tracked, [])
    assert dep.main(["--expect", "pseudolife-stdio", "--", "cargo", "check"]) == 1
    err = capsys.readouterr().err
    assert err.count("FAIL") == 1 and RECORDING in err
    assert "beside the code" in err and "#[cfg(test)]" in err and "SHIPPED_DATA" in err
    assert "CodeQL" not in err


def test_the_command_line_names_an_unused_exception_the_build_and_the_ways_to_fix_it(
        tmp_path, monkeypatch, capsys):
    repo, messages, metadata, tracked = _real_tree(tmp_path, prompts=REAL_PROMPTS[1:])
    _fake_subprocess(monkeypatch, repo.as_posix(), messages, metadata, tracked, [])
    assert dep.main(["--expect", "pseudolife-stdio", "--", "cargo", "check", "--locked"]) == 1
    err = capsys.readouterr().err
    assert err.count("FAIL") == 1 and REAL_PROMPTS[0] in err
    assert f"({sys.platform}: cargo check --locked)" in err
    assert "delete an entry that no build needs" in err and "`build`" in err


@pytest.mark.parametrize("argv, cwd", [(["--cwd", "rust"], "rust"), ([], ".")], ids=["cwd", "default"])
def test_cargo_rustc_and_git_run_in_the_compile_steps_directory(tmp_path, monkeypatch, argv, cwd):
    # rustup picks the toolchain from the working directory's rust-toolchain.toml,
    # so a rerun from elsewhere would be a different build.
    repo, messages, metadata, tracked = _real_tree(tmp_path)
    cwds = []
    _fake_subprocess(monkeypatch, repo.as_posix(), messages, metadata, tracked, [], cwds)
    assert dep.main([*argv, "--expect", "pseudolife-stdio", "--", "cargo", "check"]) == 0
    assert {tool for tool, _ in cwds} == {"cargo", "rustc", "git"}
    assert all(where == cwd for tool, where in cwds if tool != "git" or where != repo.as_posix()), cwds


def test_a_relative_cargo_home_is_resolved_where_cargo_runs(tmp_path, monkeypatch):
    # Cargo resolves a relative CARGO_HOME against its own working directory,
    # so the registry root the check allows must too.
    repo, messages, metadata, tracked = _real_tree(tmp_path)
    _fake_subprocess(monkeypatch, repo.as_posix(), messages, metadata, tracked, [])
    monkeypatch.setenv("CARGO_HOME", "cargo-home")
    seen = []
    real_check = dep.check
    monkeypatch.setattr(dep, "check", lambda *a, **kw: seen.append(kw["outside_roots"]) or real_check(*a, **kw))
    assert dep.main(["--cwd", "rust", "--expect", "pseudolife-stdio", "--", "cargo", "check"]) == 0
    assert seen[0][:2] == [os.path.abspath(os.path.join("rust", "cargo-home", "registry")),
                           os.path.abspath(os.path.join("rust", "cargo-home", "git"))]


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


# From the repository root, as the batch harness reader (ops/harness_selection.py)
# requires of a Python script step; --cwd runs cargo where the compile ran, so
# the rerun sees the same rust-toolchain.toml and stays fresh.
PREFIX = "python ops/codeql_depinfo.py --cwd rust --expect "

# Every compile a batch runs, by job and step, the literal command, and the
# check step that reruns it.
ALL_CMD = "cargo check --locked --all-targets -j 4"
HARNESS_CMD = "cargo check --locked --all-targets -p pseudolife-daemon --features harness,mutants -j 4"
NO_DEFAULT_CMD = "cargo check --locked --all-targets --no-default-features -p pseudolife-stdio -j 4"
CANDIDATE_CMD = "cargo build --locked --release --bin pseudolife-stdio --bin pseudolife-daemon -j 3"
HARNESS_CANDIDATE_CMD = ("cargo build --locked --release -p pseudolife-daemon --bins "
                         "--features mutants,graph-harness,contract-harness,principal-harness -j 3")
CLIENT_CMD = "cargo build --locked -p pseudolife-stdio -j 4"
MACOS_CLIENT = ("ci.yml", "test-lite-macos", "Build the native client the installer tests run")
MACOS_CLIENT_CMD = "cargo build --locked -p pseudolife-stdio -p pseudolife-extractor-fixtures -j 4"
RELEASE_CMD = ("cargo build --manifest-path rust/Cargo.toml --locked --release --bin pseudolife-stdio "
               "--target ${{ matrix.target }} -j 3")
# A step run from the repository root, not rust/, names the script from there.
ROOT_PREFIX = "python ops/codeql_depinfo.py --expect "
CHECKED = {
    ("rust.yml", "rust", "Check all targets"):
        ("pseudolife-stdio,pseudolife-daemon,pseudolife-extractor-fixtures", "check_all", ALL_CMD),
    ("rust.yml", "rust", "Check write-path harness targets"):
        ("pseudolife-daemon", "check_harness", HARNESS_CMD),
    ("rust.yml", "rust", "Check all targets without default features"):
        ("pseudolife-stdio,pseudolife-extractor-fixtures", "check_no_default", NO_DEFAULT_CMD),
    ("rust.yml", "candidate", "Build candidate"):
        ("pseudolife-stdio,pseudolife-daemon", None, CANDIDATE_CMD),
    ("rust.yml", "candidate-harness", "Build embedding candidate"):
        ("pseudolife-daemon", None, HARNESS_CANDIDATE_CMD),
    ("rust.yml", "stress-candidate", "Build candidate"):
        ("pseudolife-stdio,pseudolife-daemon", None, CANDIDATE_CMD),
    ("rust.yml", "stress-candidate-harness", "Build embedding candidate"):
        ("pseudolife-daemon", None, HARNESS_CANDIDATE_CMD),
    MACOS_CLIENT: ("pseudolife-stdio,pseudolife-extractor-fixtures", None, MACOS_CLIENT_CMD),
    # Every release target and OS, macOS and aarch64 included, before the
    # binary is packaged.
    ("release.yml", "rust-assets", "Build the native CLI"):
        ("pseudolife-stdio", None, RELEASE_CMD),
}
ALL = ("rust.yml", "rust", "Check all targets")
NO_DEFAULT = ("rust.yml", "rust", "Check all targets without default features")
CANDIDATE = ("rust.yml", "candidate", "Build candidate")
# A compile with no check of its own, with the checked step that sees the same
# configuration (features, profile, target, OS) and so the same file list.
# Equivalence holds while no local crate is shared between workspace packages
# with different features: today shim and daemon share none (the only local
# path dependency is the featureless dev-dependency extractor fixtures), so
# `-p pseudolife-stdio` compiles each local crate as the workspace check does.
COVERED = {
    ("rust.yml", "rust", "Clippy"):
        ("cargo clippy --locked --all-targets -j 4 -- -D warnings", ALL),
    ("rust.yml", "rust", "Provision the pinned PDFium library for the PDF tests"):
        ("cargo run --locked -p pseudolife-daemon -j 4 -- provision pdfium", ALL),
    ("rust.yml", "rust", "Build the selected PR precheck candidate"):
        (CLIENT_CMD, ALL),
    ("rust.yml", "rust", "Nextest"):
        ("cargo nextest run --locked --all-targets --profile ci -j 4", ALL),
    ("rust.yml", "rust", "Clippy without default features"):
        ("cargo clippy --locked --all-targets --no-default-features -p pseudolife-stdio -j 4 -- -D warnings",
         NO_DEFAULT),
    ("rust.yml", "rust", "Nextest without default features"):
        ("cargo nextest run --locked --no-default-features -p pseudolife-stdio --lib --test 'board_*' "
         "--test board_without_delivery --profile ci -j 4 -E 'test(/^board::/) | binary(/^board_/)' "
         "--no-tests fail", NO_DEFAULT),
    # --lib builds the shim as a test. Its only local non-test units are
    # the featureless fixture library and its build script, both built by
    # MACOS_CLIENT on the same runner (the test profile inherits dev).
    ("ci.yml", "test-lite-macos", "Exercise updater terminal resume and first-answer publication"):
        ("cargo test --locked -p pseudolife-stdio --lib -j 4 -- --include-ignored update_prompt_background_resume "
         "first_upgrade_records_once_before_pinning_and_respects_a_concurrent_no "
         "interrupted_first_publication_needs_no_cleanup_to_be_readable "
         "first_upgrade_distinguishes_a_visible_choice_from_a_failed_save", MACOS_CLIENT),
    # The rust job's own OSes (ubuntu-latest, windows-latest) run "Check all targets".
    ("ci.yml", "test", "Build the native client the installer tests run"): (CLIENT_CMD, ALL),
    ("ci.yml", "test-lite-windows", "Build the native client the installer tests run"): (CLIENT_CMD, ALL),
    ("ci.yml", "test-windows-nightly", "Build the native client the installer tests run"): (CLIENT_CMD, ALL),
    # The real-Codex hook nightly's client, on the Rust job's OSes.
    ("codex-hooks.yml", "hooks", "Build the native client the hook test runs"): (CLIENT_CMD, ALL),
    # The daemon image: the candidate's release bins on linux/amd64, which the
    # Rust job's "Docker image" step and the release build from this file.
    ("ops/Dockerfile.daemon-rust", None, None):
        ("cargo build --manifest-path rust/Cargo.toml --locked --release --bin pseudolife-daemon "
         "--bin pseudolife-stdio -j 3 \\", CANDIDATE),
}
# A compile no batch runs, with the reason it is outside the check.
EXCLUDED: dict = {}
# Cargo subcommands that compile nothing; any other cargo call is a compile.
NOT_COMPILES = {"fmt", "metadata", "tree", "locate-project", "pkgid", "version"}
CHECK_LINE = re.compile(r"(?:" + re.escape(PREFIX) + "|" + re.escape(ROOT_PREFIX) + r")[a-z0-9,-]+ -- "
                        r"cargo (?:check|build)(?: (?:[^\s;&|`$()<>]+|\$\{\{ matrix\.target \}\}))*")


def _compile_lines(text):
    """Each line of a shell block that runs cargo, unless it runs only `cargo fmt` and the like."""
    found = []
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#") or CHECK_LINE.fullmatch(line):
            continue
        tokens = [t for t in re.split(r"[\s;&|()`\"']+", line) if t]
        for i, token in enumerate(tokens):
            if token.rsplit("/", 1)[-1].rsplit("\\", 1)[-1] in ("cargo", "cargo.exe"):
                sub = next((t for t in tokens[i + 1:] if not t.startswith(("-", "+"))), None)
                if sub not in NOT_COMPILES:
                    found.append(line)
                    break
    return found


def _cargo_line(text):
    lines = _compile_lines(text)
    assert len(lines) == 1, text
    return lines[0]


def _every_compile():
    """{(file, job, step): [lines]} for every workflow step and Dockerfile that runs cargo."""
    found = {}
    for path in sorted((ROOT / ".github/workflows").glob("*.y*ml")):
        jobs = yaml.safe_load(path.read_text(encoding="utf-8")).get("jobs", {})
        for job_name, job in jobs.items():
            for step in job.get("steps", []):
                blocks = [step.get("run", "")] + [str(v) for v in (step.get("with") or {}).values()]
                lines = [l for b in blocks for l in _compile_lines(b)]
                if lines:
                    found[(path.name, job_name, step.get("name"))] = lines
    for path in sorted(ROOT.glob("**/Dockerfile*")):
        if ".git" in path.parts or "target" in path.parts:
            continue
        lines = _compile_lines(path.read_text(encoding="utf-8"))
        if lines:
            found[(path.relative_to(ROOT).as_posix(), None, None)] = lines
    return found


def test_the_compile_scan_counts_every_cargo_call_but_the_checks_own():
    assert _compile_lines("cargo +1.94.0 build -p x") == ["cargo +1.94.0 build -p x"]
    assert _compile_lines("cargo --locked build") == ["cargo --locked build"]
    assert _compile_lines("~/.cargo/bin/cargo test") == ["~/.cargo/bin/cargo test"]
    assert _compile_lines("cd rust && cargo doc") == ["cd rust && cargo doc"]
    assert _compile_lines("cargo") == ["cargo"]
    assert _compile_lines("cargo fmt --all -- --check\ncargo metadata --no-deps") == []
    assert _compile_lines("# cargo build in a comment\nrm -rf ~/.cargo/registry") == []
    check = f"{PREFIX}x -- cargo check --locked"
    assert _compile_lines(check) == []
    assert _compile_lines(f"{ROOT_PREFIX}x -- cargo build --target ${{{{ matrix.target }}}} -j 3") == []
    assert _compile_lines(f"{ROOT_PREFIX}x -- cargo build --target ${{{{ secrets.x }}}}") != []
    assert _compile_lines(check + " && cargo build --features y") == [check + " && cargo build --features y"]


@pytest.mark.parametrize("key", sorted(CHECKED))
def test_each_batch_compile_is_rerun_by_the_check_right_after_it(key):
    workflow, job_name, step_name = key
    expect, step_id, literal = CHECKED[key]
    steps = _jobs(workflow)[job_name]["steps"]
    names = [s.get("name") for s in steps]
    i = names.index(step_name)
    compile_step, check_step = steps[i], steps[i + 1]
    if step_id:
        assert compile_step.get("id") == step_id
    command = _cargo_line(compile_step["run"])
    assert command == literal
    prefix = ROOT_PREFIX if workflow == "release.yml" else PREFIX
    assert check_step["run"].strip() == f"{prefix}{expect} -- {command}"
    assert check_step.get("name") == "Check no test-only file is compiled into non-test code"
    assert "continue-on-error" not in check_step and "shell" not in check_step
    # The rerun must build what the step built: no step-level environment on
    # either side (the checker also refuses any unit its rerun rebuilds).
    assert "env" not in compile_step and "env" not in check_step
    if workflow == "ci.yml":
        assert compile_step.get("working-directory") == "rust"
    elif workflow == "release.yml":
        # The release build runs from the root with --manifest-path, so its
        # rerun does too, without --cwd.
        assert "defaults" not in _jobs(workflow)[job_name]
        assert "working-directory" not in compile_step
    else:
        assert _jobs(workflow)[job_name]["defaults"]["run"]["working-directory"] == "rust"
        assert "working-directory" not in compile_step
    assert check_step.get("working-directory") == "."
    if step_id:
        assert check_step["if"] == f"${{{{ !cancelled() && steps.{step_id}.outcome == 'success' }}}}"
    else:
        assert "if" not in check_step


def test_every_cargo_compile_in_ci_is_checked_covered_or_excluded():
    # A new compile fails here until someone decides whether its configuration
    # (features, profile, target, OS) is one the check sees.
    found = _every_compile()
    known = {**{k: [v[2]] for k, v in CHECKED.items()},
             **{k: [v[0]] for k, v in COVERED.items()},
             **{k: [v[0]] for k, v in EXCLUDED.items()}}
    assert found == known


@pytest.mark.parametrize("key", sorted(COVERED))
def test_a_covered_compile_names_a_checked_step(key):
    # Same features, profile and target as the named check step on the
    # same OSes; the literal pins above bring a change to either back here.
    assert COVERED[key][1] in CHECKED


def test_the_check_runs_on_every_os_the_rust_jobs_build():
    jobs = _jobs("rust.yml")
    for name in ("rust", "candidate", "candidate-harness"):
        assert jobs[name]["strategy"]["matrix"]["os"] == ["ubuntu-latest", "windows-latest"], name
    assert _jobs("ci.yml")["test-lite-macos"]["runs-on"] == "macos-latest"
    targets = {t["target"] for t in _jobs("release.yml")["rust-assets"]["strategy"]["matrix"]["include"]}
    assert {"aarch64-apple-darwin", "x86_64-apple-darwin", "aarch64-unknown-linux-gnu"} <= targets


@FLAVOURS
def test_a_file_outside_the_repository_and_the_named_roots_is_refused(fl):
    w = World(fl)
    elsewhere = "C:\\temp\\copied.rs" if fl.windows else "/tmp/copied.rs"
    w.files[elsewhere] = ""
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), elsewhere])
    refused(w, "outside the repository")


@FLAVOURS
def test_build_output_that_resolves_into_a_test_only_file_fails(fl):
    w = World(fl)
    out_dir = w.build_script()
    generated = fl.join(out_dir, "gen.rs")
    w.files[generated] = ""
    w.links[generated] = w.p("rust/shim/tests/data/blob.json")
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), generated])
    problems = w.run().problems
    assert len(problems) == 1 and "rust/shim/tests/data/blob.json" in problems[0]


@FLAVOURS
def test_an_output_directory_outside_the_target_directory_is_refused(fl):
    # A build script could point its output directory at a test folder; only
    # cargo's own target directory holds build output.
    w = World(fl)
    out_dir = w.build_script()
    w.links[out_dir] = w.p("rust/shim/tests")
    w.unit()
    refused(w, "outside cargo's target directory")


@FLAVOURS
def test_a_registry_package_inside_the_repository_is_refused(fl):
    w = World(fl)
    w.unit()
    w.unit(name="vendored", local=False, depinfo=False, package="vendored", h=HASH2)
    w.messages[-1]["manifest_path"] = w.p("rust/vendor/vendored/Cargo.toml")
    refused(w, "not outside the repository")


@FLAVOURS
def test_the_package_name_comes_from_cargo_metadata(fl):
    # Cargo leaves the name out of a package id when it equals the folder's.
    w = World(fl)
    w.local("pseudolife-stdio", pid=f"path+file://{w.ws}/pseudolife-stdio#0.28.0")
    w.unit()
    w.messages[-1]["package_id"] = f"path+file://{w.ws}/pseudolife-stdio#0.28.0"
    assert w.run().problems == []


def test_a_local_package_cargo_metadata_does_not_list_is_refused():
    w = World()
    w.unit()
    w.packages.clear()
    refused(w, "does not list as a workspace member")


def test_cargo_metadata_without_a_target_directory_is_refused():
    w = World()
    w.unit()
    w.target = None
    refused(w, "target directory")


@FLAVOURS
def test_an_outside_root_inside_the_repository_is_refused(fl):
    # A CARGO_HOME or toolchain inside the checkout would let any file
    # there pass as "registry".
    w = World(fl)
    w.unit()
    w.roots.append(w.p("rust/vendor"))
    refused(w, "outside root lies in the repository")


@pytest.mark.parametrize("fl", [MACOS, WINDOWS], ids=["macos", "windows"])
def test_a_listed_spelling_is_judged_by_the_tracked_name_codeql_sees(fl):
    # The globs match case-sensitively, as CodeQL does, so only the tracked
    # spelling shows that SHIM/TESTS/DATA/BLOB.JSON is a test-only file.
    w = World(fl)
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), w.rel_ws("SHIM/TESTS/DATA/BLOB.JSON")])
    problems = w.run().problems
    assert len(problems) == 1 and "rust/shim/tests/data/blob.json" in problems[0]


@FLAVOURS
@pytest.mark.parametrize("watched", ["../..", "../../.."], ids=["repository", "above-it"])
def test_a_build_script_watching_the_repository_or_a_folder_above_it_fails(fl, watched):
    w = World(fl)
    w.dirs |= {w.repo, fl.mod.dirname(w.repo)}
    w.build_script(output=f"cargo:rerun-if-changed={watched}\n")
    w.unit()
    problems = w.run().problems
    assert len(problems) == 1 and "holding the repository" in problems[0]


@FLAVOURS
def test_a_watched_folder_outside_the_repository_holds_no_tracked_file(fl):
    w = World(fl)
    outside = "C:\\sdk\\include" if fl.windows else "/opt/sdk/include"
    w.dirs.add(outside)
    w.build_script(output=f"cargo:rerun-if-changed={outside}\n")
    w.unit(deps=[w.rel_ws("shim/src/lib.rs"), outside])
    assert w.run().problems == []


@pytest.mark.parametrize("stdout, metadata", [("[1, 2]\n", {}), ("", [1])], ids=["message", "metadata"])
def test_the_command_line_refuses_json_that_is_not_an_object(tmp_path, monkeypatch, capsys, stdout, metadata):
    repo, messages, good_metadata, tracked = _real_tree(tmp_path)
    def run(cmd, **kw):
        if cmd[:2] == ["cargo", "metadata"]:
            return _Run(json.dumps(metadata or good_metadata).encode())
        if cmd[:2] == ["git", "rev-parse"]:
            return _Run(f"{repo.as_posix()}\n".encode())
        if cmd[:2] == ["git", "ls-files"]:
            return _Run("\0".join(tracked).encode())
        if cmd == ["rustc", "--print", "sysroot"]:
            return _Run(b"/toolchain\n")
        return _Run((stdout or "\n".join(json.dumps(m) for m in messages)).encode())
    monkeypatch.setattr(dep.subprocess, "run", run)
    assert dep.main(["--expect", "pseudolife-stdio", "--", "cargo", "check"]) == 2
    assert "not an object" in capsys.readouterr().err


@pytest.mark.parametrize("key", sorted(CHECKED))
def test_a_job_that_runs_the_check_sets_up_python_before_it(key):
    # The check runs as `python`, which a runner provides only after
    # actions/setup-python (ubuntu images ship python3 alone).
    workflow, job_name, _ = key
    steps = _jobs(workflow)[job_name]["steps"]
    first = next(i for i, s in enumerate(steps)
                 if re.match(r"python ops/codeql_depinfo\.py ", s.get("run", "").strip()))
    setups = [s for s in steps[:first] if str(s.get("uses", "")).startswith("actions/setup-python@")]
    assert setups and all("if" not in s for s in setups), key


@FLAVOURS
@pytest.mark.parametrize("local", [True, False], ids=["local", "third-party"])
@pytest.mark.parametrize("fresh", [False, None], ids=["rebuilt", "unreported"])
def test_a_unit_the_rerun_rebuilt_is_refused(fl, local, fresh):
    # The check must judge exactly what the CI step compiled. A rerun that
    # rebuilds a unit is a different configuration (step env, $GITHUB_ENV,
    # a toolchain change between the steps), whose dep-info proves nothing
    # about the build CI kept.
    w = World(fl)
    w.unit()
    if not local:
        w.unit(name="serde", local=False, depinfo=False, package="serde", h=HASH2)
    if fresh is None:
        del w.messages[-1]["fresh"]
    else:
        w.messages[-1]["fresh"] = fresh
    refused(w, "rebuilt")


@pytest.mark.parametrize("fl", [MACOS, WINDOWS], ids=["macos", "windows"])
def test_a_folded_prefix_that_changes_length_still_places_the_path(fl):
    # 'İ'.lower() is two code points, so slicing the original path by the
    # folded prefix's length would misplace everything under it.
    root = fl.join("C:\\" if fl.windows else "/", "w", "\u0130x", "repo")
    path = fl.join(root, "rust", "shim", "tests", "x.rs")
    assert fl.within(root, path) == "rust/shim/tests/x.rs"
    assert fl.within(root.lower(), path) == "rust/shim/tests/x.rs"
    assert fl.within(root, root) is None
    assert fl.within(root, fl.join(root + "2", "a.rs")) is None
