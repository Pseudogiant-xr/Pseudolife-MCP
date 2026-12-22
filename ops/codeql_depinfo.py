"""Prove from the compiler's own records that no test-only file reaches a
non-test Rust build, and no test or evaluation data a shipped one.

`.github/codeql/test-only-paths.json` names the files CodeQL skips as test
code, and `tests/test_codeql_test_code.py` checks each Rust one by reading
source as text. A text reader cannot see every way a file gets compiled
(a procedural macro emitting `include!`, macro indirection), so this check
asks the compiler instead: rustc writes dep-info (a `.d` file) listing
every source file a compilation unit read, whatever produced the edge.

Run it from the repository root with the exact cargo command a CI step has
just run, and that step's working directory as `--cwd`:

    python ops/codeql_depinfo.py --cwd rust --expect pseudolife-stdio,pseudolife-daemon \\
        -- cargo check --locked --all-targets -j 4

It reruns that command with `--message-format=json` and refuses unless
cargo reports every unit fresh, so it judges exactly the build the step
made (and takes about a second), takes the units cargo reports, and for each
non-test unit of a local package (a lib, bin, proc-macro or build script
not compiled as a test) reads that unit's dep-info. It fails when any file
listed there matches a test-only glob, and when a build script of the run
declares a test-only file in `cargo:rerun-if-changed`.

It judges a second rule on the same records: no input of a shipped program
lies in a folder that holds test or evaluation data (DATA_FOLDERS), so those
folders can be cleaned up without breaking a program. A file that must stay in
one is named in SHIPPED_DATA with its reason, and an entry the check passes
without fails too. A unit ships unless NEVER_SHIPS names its package or one of
the features it was built with, so an unknown package or feature is judged.
DATA_FOLDERS is separate from the CodeQL globs: CodeQL still analyses those
folders. One `include_str!` line fails in shipped code and passes in a
`#[cfg(test)]` module, where only the test unit's dep-info names the file. What
a build script declares counts as an input here, read or only watched: cargo
lists it among the program's own inputs, and a script that turned a recording
into code would show in no other way.

It fails closed: it refuses, rather than passes, on a unit it cannot
classify, a unit with no dep-info it can prove is that unit's, a dep-info
line it cannot parse, a listed file that does not exist, a file inside the
repository that is neither tracked nor in one of the run's build-script
output directories, a failed build, or an expected package with no
non-test unit. A file a unit read must be tracked, lie in one of this run's
build-script output directories (which must resolve inside cargo's target
directory), or lie under the cargo registry, cargo's git checkouts or the
toolchain. A listed folder (cargo lists the folders a build script watches)
fails when it holds a tracked test-only file, the repository itself or a
folder above it included; any other folder holds no tracked file and passes.

What it cannot see: configurations no CI step runs it on; a build script
that copies a test-only file into its output directory without declaring
it (the dep-info then names the copy); what a build script's own compiler
run reads beyond the files it declares (the extractor fixtures' build
script compiles `../stub.rs` and `../launcher.rs`, so only those two are
judged); a procedural macro that reads a file with `std::fs` rather than
emitting `include!`; and values a build script passes through
`cargo:rustc-env` or `cargo:rustc-cfg`. A build script's declarations are
judged where they name a test-only file or a folder holding one; one that
names an untracked or missing path is not refused, since a script may
watch a file it creates. The second rule knows test data by its folder, so it
does not see a table of test cases kept beside the code in `src`.
Standard library only;
the unit tests (`tests/test_codeql_depinfo.py`) feed it recorded and
synthetic dep-info and spawn nothing.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import ntpath
import os
import posixpath
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path


def _load_reader():
    name = "_codeql_depinfo_reader"
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(
        name, Path(__file__).resolve().with_name("codeql_test_code.py"))
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


reader = _load_reader()


class Refusal(Exception):
    """The check cannot reach a verdict; it never passes on one of these."""


# --- paths -----------------------------------------------------------------

@dataclass(frozen=True)
class Flavour:
    """How the platform that ran cargo spells and compares paths."""
    windows: bool
    casefold: bool

    @property
    def mod(self):
        return ntpath if self.windows else posixpath

    @property
    def sep(self) -> str:
        return "\\" if self.windows else "/"

    def fold(self, path: str) -> str:
        return path.lower() if self.casefold else path

    def absolute(self, path: str) -> str | None:
        """`path` as an absolute path of this flavour, or None when it is
        relative. Refuses the forms this check does not place."""
        if "\0" in path or "\n" in path or "\r" in path:
            raise Refusal(f"path {path!r} holds a control character")
        if not self.windows:
            if "\\" in path:
                raise Refusal(f"path {path!r} holds a backslash, which this check does not "
                              "read on this platform")
            return path if path.startswith("/") else None
        if path.startswith("\\\\?\\") and re.match(r"[A-Za-z]:[\\/]", path[4:]):
            path = path[4:]
        if re.match(r"[A-Za-z]:[\\/]", path):
            return path
        if path.startswith(("\\", "/")) or re.match(r"[A-Za-z]:", path):
            raise Refusal(f"path {path!r} is rooted without a drive, a device or UNC path, "
                          "or drive-relative; this check places only C:\\... and relative paths")
        return None

    def normpath(self, path: str) -> str:
        return self.mod.normpath(path)

    def join(self, base: str, *parts: str) -> str:
        return self.mod.join(base, *parts)

    def within(self, root: str, path: str) -> str | None:
        """`path` relative to `root` as a POSIX path, or None outside it.
        Compares whole components, since folding can change a string's
        length ('İ'.lower() is two code points)."""
        root_parts = [p for p in self.normpath(root).split(self.sep) if p]
        path_parts = [p for p in self.normpath(path).split(self.sep) if p]
        if len(path_parts) <= len(root_parts) or any(
                self.fold(a) != self.fold(b) for a, b in zip(root_parts, path_parts)):
            return None
        return "/".join(path_parts[len(root_parts):])


class FileSystem:
    """The real file system; tests substitute their own."""

    def read_text(self, path: str) -> str | None:
        try:
            return Path(path).read_text(encoding="utf-8")
        except FileNotFoundError:
            return None

    def realpath(self, path: str) -> str:
        return os.path.realpath(path)

    def is_file(self, path: str) -> bool:
        return os.path.isfile(path)

    def is_dir(self, path: str) -> bool:
        return os.path.isdir(path)


# --- what ships, and where test data lives -------------------------------------

def _folder(glob: str, why: str):
    return reader.Glob(glob, "rust", why, reader.compile_glob(glob))


# Folders whose files are test or evaluation data, or the tools that make and
# read it. `rust/*/tests/**` is not repeated here: it is a CodeQL test-only
# glob, which every non-test unit is already checked against.
DATA_FOLDERS = (
    _folder("evals/**", "evaluation code, prompts and results"),
    _folder("tests/**", "the Python suite and its fixtures"),
    _folder("rust/daemon/harness/**", "the daemon's test harness and its recordings"),
    _folder("rust/*_harness/**", "the client's test harnesses and their recordings"),
    _folder("rust/harness_support/**", "code the test harnesses share"),
    _folder("rust/ci/**", "CI tools, their tests and their tables"),
    _folder("rust/evidence/**", "results of recorded runs"),
    _folder("docs/evidence/**", "results of recorded runs"),
    _folder("rust/*.json", "test inventories and evidence of the Rust port"),
    _folder("**/goldens/**", "test recordings"),
    _folder("**/fixtures/**", "test fixtures"),
    _folder("**/testdata/**", "test data beside the code it tests"),
)


@dataclass(frozen=True)
class DataException:
    """Why a shipped program is built from a file in one of those folders.
    `build` is for a file that only some builds of the package read (one
    platform, feature or profile): one CI build that does, as its platform
    and command ("linux: cargo check --locked --all-targets -j 4")."""
    why: str
    build: str | None = None


# The exceptions, by (package, file). An entry is needed exactly when this check
# fails without it, so the same records find one that is not needed: in every
# build of the package, or only in the build the entry names.
SHIPPED_DATA = {
    ("pseudolife-stdio", "evals/prompts/assistant_facts_provenance.txt"): DataException(
        "the evaluation scripts beside it generate and read this prompt"),
    ("pseudolife-stdio", "evals/prompts/sonnet_extractor_v5.md"): DataException(
        "users' settings hold this path: it is the autostart scripts' default prompt file "
        "and the example value in ops/.env.example"),
}

# (package, feature): why no unit built with the feature ships; feature None
# is the whole package. No release build or image enables one of these.
NEVER_SHIPS = {
    ("pseudolife-extractor-fixtures", None): "stub programs for the client's tests, a dev-dependency",
    ("pseudolife-daemon", "mutants"): "deliberate breaks the harness must catch",
    ("pseudolife-daemon", "harness"): "test access to the write tools",
    ("pseudolife-daemon", "contract-harness"): "builds the dream-contract test program",
    ("pseudolife-daemon", "principal-harness"): "the principal store's differential driver",
    ("pseudolife-daemon", "graph-harness"): "builds the graph-contract test program, whose source "
                                            "is in the harness folder",
}


# --- dep-info ----------------------------------------------------------------

@dataclass
class DepInfo:
    targets: list[str]
    deps: list[str]


def _words(line: str) -> list[str]:
    """Split a dep-info rule on unescaped spaces; `\\ ` is a space inside a
    path (the only escape rustc and cargo write)."""
    words, current, i = [], [], 0
    while i < len(line):
        ch = line[i]
        if ch == "\\" and i + 1 < len(line) and line[i + 1] == " ":
            current.append(" ")
            i += 2
            continue
        if ch == " ":
            if not current:
                raise Refusal(f"dep-info rule {line!r} has an empty word")
            words.append("".join(current))
            current = []
        else:
            current.append(ch)
        i += 1
    if current:
        words.append("".join(current))
    elif line.endswith(" "):
        raise Refusal(f"dep-info rule {line!r} ends with a space")
    return words


def parse_depinfo(text: str) -> DepInfo:
    """Parse a rustc dep-info file (rules `target: deps`, one empty rule per
    dependency, `# env-dep:` comments) or the one-rule file cargo writes
    beside an uplifted artifact. Anything else is refused."""
    if "\r" in text:
        raise Refusal("dep-info holds a carriage return")
    rules: list[tuple[str, list[str]]] = []
    for line in text.split("\n"):
        if not line or line.startswith("# env-dep:"):
            continue
        if line.startswith("#"):
            raise Refusal(f"dep-info line {line!r} is a comment this check does not know")
        words = _words(line)
        if not words or not words[0].endswith(":") or len(words[0]) < 2:
            raise Refusal(f"dep-info line {line!r} is not `target: dependencies`")
        if any(w.endswith(":") for w in words[1:]):
            raise Refusal(f"dep-info line {line!r} has a dependency ending in `:`")
        rules.append((words[0][:-1], words[1:]))
    full = [(t, d) for t, d in rules if d]
    empty = [t for t, d in rules if not d]
    if not full:
        raise Refusal("dep-info names no dependencies")
    deps = full[0][1]
    if any(d != deps for _, d in full[1:]):
        raise Refusal("dep-info rules list different dependencies")
    if empty:
        # rustc's form: every dependency also stands alone as an empty rule,
        # one per line, which cross-checks the split of the rule above.
        if sorted(empty) != sorted(deps):
            raise Refusal("dep-info's dependency rules disagree with its target rule "
                          "(a path this check split wrongly)")
    elif len(full) != 1:
        raise Refusal("dep-info has several rules and no per-dependency rules")
    return DepInfo([t for t, _ in full], deps)


# --- cargo's messages ----------------------------------------------------------

LIB_KINDS = frozenset({"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"})
ARTIFACT_SUFFIXES = (".exe", ".pdb", ".rlib", ".rmeta", ".so", ".dylib", ".dll", ".lib",
                     ".exp", ".a", ".wasm", ".js")


@dataclass
class Unit:
    package_id: str
    package: str
    kinds: list[str]
    name: str
    src_path: str
    manifest_path: str
    filenames: list[str]
    features: list[str]

    def label(self) -> str:
        return f"{self.package} {'/'.join(self.kinds)} {self.name}"

    def ships(self) -> bool:
        return not any((self.package, f) in NEVER_SHIPS for f in (None, *self.features))


def classify(message: dict) -> str:
    """"local-non-test", "local-test" or "third-party" for one
    compiler-artifact message; Refusal for anything unrecognised."""
    package_id = message.get("package_id")
    target = message.get("target")
    profile = message.get("profile")
    if not isinstance(package_id, str) or not isinstance(target, dict) or not isinstance(profile, dict):
        raise Refusal(f"compiler-artifact message without package, target or profile: {message!r}")
    if package_id.startswith(("registry+", "git+", "sparse+")):
        return "third-party"
    if not package_id.startswith("path+file://"):
        raise Refusal(f"package id {package_id!r} is neither a local path nor a registry or git source")
    kinds, test = target.get("kind"), profile.get("test")
    if (not isinstance(kinds, list) or not kinds or not all(isinstance(k, str) for k in kinds)
            or not isinstance(test, bool)):
        raise Refusal(f"{package_id}: target kind {kinds!r} or profile test {test!r} unreadable")
    if {"bench", "example"} & set(kinds):
        raise Refusal(f"{package_id}: a {'/'.join(kinds)} target, which this check does not "
                      "classify (none is in the tree; decide whether it is test code first)")
    if kinds == ["custom-build"]:
        if test:
            raise Refusal(f"{package_id}: a build script compiled as a test")
        return "local-non-test"
    if set(kinds) <= LIB_KINDS or kinds == ["bin"]:
        return "local-test" if test else "local-non-test"
    if kinds == ["test"]:
        if not test:
            raise Refusal(f"{package_id}: an integration test target not compiled as a test")
        return "local-test"
    raise Refusal(f"{package_id}: target kind {kinds!r} is not one this check classifies")


def _unit(message: dict, package: str) -> Unit:
    target = message["target"]
    for key in ("name", "src_path"):
        if not isinstance(target.get(key), str):
            raise Refusal(f"{message['package_id']}: target {key} unreadable")
    filenames = message.get("filenames")
    if (not isinstance(filenames, list) or not filenames
            or not all(isinstance(f, str) for f in filenames)):
        raise Refusal(f"{message['package_id']} {target['name']}: no artifact file names")
    if not isinstance(message.get("manifest_path"), str):
        raise Refusal(f"{message['package_id']}: manifest path unreadable")
    features = message.get("features")
    if not isinstance(features, list) or not all(isinstance(f, str) for f in features):
        raise Refusal(f"{message['package_id']} {target['name']}: features {features!r} unreadable")
    return Unit(message["package_id"], package, target["kind"], target["name"],
                target["src_path"], message["manifest_path"], filenames, features)


# --- the check ---------------------------------------------------------------

@dataclass
class Report:
    problems: list[str] = field(default_factory=list)
    data_problems: list[str] = field(default_factory=list)
    unused_exceptions: list[str] = field(default_factory=list)
    non_test_units: int = 0
    shipped_units: int = 0
    test_units: int = 0
    third_party_units: int = 0
    repo_files: set[str] = field(default_factory=set)
    build_outputs: set[str] = field(default_factory=set)
    outside: int = 0
    build_scripts: int = 0


def _depinfo_candidates(unit: Unit, fl: Flavour) -> list[tuple[str, str]]:
    """(dep-info path, the artifact it must name) for each artifact file."""
    crate = unit.name.replace("-", "_")
    out = []
    for artifact in unit.filenames:
        if fl.absolute(artifact) is None:
            raise Refusal(f"{unit.label()}: artifact path {artifact!r} is not absolute")
        folder, base = fl.mod.split(artifact)
        if unit.kinds == ["custom-build"]:
            m = re.fullmatch(r".+-([0-9a-f]{16})", fl.mod.basename(folder))
            if not m:
                raise Refusal(f"{unit.label()}: build script folder {folder!r} has no unit hash")
            stem = f"{crate}-{m.group(1)}"
            out.append((fl.join(folder, stem + ".d"), fl.join(folder, stem)))
            continue
        m = re.fullmatch(rf"(?:lib)?{re.escape(crate)}-([0-9a-f]{{16}})(\..+)", base)
        if m:
            out.append((fl.join(folder, f"{crate}-{m.group(1)}.d"), artifact))
            continue
        stem = base
        for suffix in ARTIFACT_SUFFIXES:
            if base.endswith(suffix):
                stem = base[: -len(suffix)]
                break
        out.append((fl.join(folder, stem + ".d"), artifact))
    return out


def _owned_depinfo(unit: Unit, fl: Flavour, fs: FileSystem) -> list[tuple[str, DepInfo]]:
    """The dep-info files proved to be this unit's: each names one of the
    unit's artifacts (for a build script, the hashed executable beside its
    uplifted copy) as a target."""
    owned: dict[str, DepInfo] = {}
    for path, artifact in _depinfo_candidates(unit, fl):
        if path in owned:
            continue
        text = fs.read_text(path)
        if text is None:
            continue
        info = parse_depinfo(text)
        wanted = fl.fold(fl.normpath(artifact))
        names = {fl.fold(fl.normpath(t)) for t in info.targets}
        if unit.kinds == ["custom-build"]:
            names |= {n[:-4] for n in names if n.endswith(".exe")}
        if wanted in names:
            owned[path] = info
    if not owned:
        raise Refusal(f"{unit.label()}: no dep-info naming its artifacts "
                      f"({', '.join(unit.filenames)}); was the build cleaned?")
    return sorted(owned.items())


def _place(entries: list[str], unit: Unit, workspace_root: str, fl: Flavour) -> list[tuple[str, str]]:
    """(as listed, absolute) for each dep-info entry. A relative entry is
    relative to rustc's working directory, which cargo sets to the workspace
    root, or to the package root for a package outside it; the base is the
    one under which the list names the unit's own crate root."""
    src = fl.fold(fl.normpath(unit.src_path))
    absolute = [fl.absolute(e) for e in entries]
    bases = [workspace_root, fl.mod.dirname(unit.manifest_path)]
    for base in bases:
        placed = [(e, a if a is not None else fl.join(base, e)) for e, a in zip(entries, absolute)]
        if any(fl.fold(fl.normpath(p)) == src for _, p in placed):
            return placed
    raise Refusal(f"{unit.label()}: its dep-info does not name its crate root {unit.src_path} "
                  "under the workspace or package root")


class _Judge:
    """Places each file a non-test unit read, accepting only what it
    recognises: a tracked file, output of one of this run's build scripts
    (whose output directory lies in cargo's target directory), or a file under
    a named root outside the repository (the cargo registry and git
    checkouts, the toolchain). Every in-repository spelling of a path, as
    listed and as resolved, is matched against the test-only globs and, for a
    shipped package, the data folders."""

    def __init__(self, *, repo_root: str, tracked: list[str], globs, data_folders, exceptions,
                 out_dirs: list[str], target_dir: str, outside_roots: list[str], fl: Flavour,
                 fs: FileSystem, report: Report):
        self.repo_root = fs.realpath(repo_root)
        self.fl, self.fs, self.globs, self.report = fl, fs, globs, report
        self.data_folders, self.exceptions = data_folders, exceptions
        self.data_reported: set[tuple[str, str]] = set()
        self.exceptions_used: set[tuple[str, str]] = set()
        target = fs.realpath(target_dir)
        self.out_dirs = []
        for out_dir in out_dirs:
            real = fs.realpath(out_dir)
            if fl.within(target, real) is None:
                raise Refusal(f"build script output directory {out_dir} resolves to {real}, "
                              f"outside cargo's target directory {target}")
            self.out_dirs.append(real)
        self.outside_roots = [fs.realpath(r) for r in outside_roots]
        if any(fl.within(self.repo_root, r) is not None or fl.fold(r) == fl.fold(self.repo_root)
               for r in self.outside_roots):
            raise Refusal(f"an outside root lies in the repository: {self.outside_roots}")
        self.tracked: dict[str, str] = {}
        for path in tracked:
            key = fl.fold(path)
            if key in self.tracked:
                raise Refusal(f"tracked files {self.tracked[key]!r} and {path!r} differ only "
                              "in case, which this platform cannot tell apart")
            self.tracked[key] = path
        self.test_only = sorted(p for p in tracked if reader.matching_glob(globs, p))
        self.data = sorted(p for p in tracked if reader.matching_glob(data_folders, p))

    def _flagged(self, why: str, rel: str | None, listed: str) -> bool:
        """Match one in-repository spelling, and the tracked spelling it
        names on this platform (the name CodeQL sees), against the globs."""
        if rel is None:
            return False
        for spelling in (rel, self.tracked.get(self.fl.fold(rel))):
            if spelling is not None and (glob := reader.matching_glob(self.globs, spelling)):
                self._flag(why, spelling, listed, glob)
                return True
        return False

    def _judge_data(self, why: str, rels: list[str | None], listed: str, package: str) -> None:
        """Match an input of a shipped unit, by its tracked name as listed
        and as resolved, against the data folders. Each file is reported once
        for a package, however many of its units have it."""
        for rel in rels:
            if rel is None:
                continue
            name = self.tracked.get(self.fl.fold(rel), rel)
            folder = reader.matching_glob(self.data_folders, name)
            if folder is None:
                continue
            if (package, name) in self.exceptions:
                self.exceptions_used.add((package, name))
            elif (package, name) not in self.data_reported:
                self.data_reported.add((package, name))
                self.report.data_problems.append(
                    f"{why} ships and has {name} among its inputs (listed as {listed}), "
                    f"but {folder.glob} holds {folder.why}")

    def _flag(self, why: str, rel: str, listed: str, glob) -> None:
        self.report.problems.append(f"{why} reads {rel} (listed as {listed}), which the "
                                    f"test-only glob {glob.glob} matches")

    def _under(self, roots: list[str], real: str) -> bool:
        return any(self.fl.within(r, real) is not None for r in roots)

    def _inside(self, files: list[str], rel: str | None, real: str) -> list[str]:
        """Those of the tracked `files` under a folder. One outside the
        repository that does not contain it holds no tracked file."""
        fl = self.fl
        if rel is not None:
            prefix = fl.fold(rel.rstrip("/") + "/")
            return [p for p in files if fl.fold(p).startswith(prefix)]
        holds_it = (fl.fold(real) == fl.fold(self.repo_root)
                    or fl.within(real, self.repo_root) is not None)
        return files if holds_it else []

    def judge(self, listed: str, path: str, why: str, *, declared: bool = False,
              ships: str | None = None) -> None:
        """One path a non-test unit read, or (declared) one a build script
        named in `cargo:rerun-if-changed`. `ships` names the unit's package
        when the unit ships, which puts the path under the data rule too."""
        fl, fs = self.fl, self.fs
        spelled = fl.within(self.repo_root, path)
        if self._flagged(why, spelled, listed):
            return
        real = fs.realpath(path)
        rel = fl.within(self.repo_root, real)
        if self._flagged(why, rel, listed):
            return
        if fs.is_dir(real):
            # Cargo lists a build script's watched folder; one that holds a
            # test-only file fails, since the script may read it.
            watched = f"{why} watches the folder {rel or 'holding the repository'} (listed as {listed})"
            if inside := self._inside(self.test_only, rel, real):
                self.report.problems.append(
                    f"{watched}, which holds test-only files such as {inside[0]}; "
                    "watch the files it reads")
            elif ships is not None and (inside := self._inside(self.data, rel, real)):
                self.report.data_problems.append(
                    f"{watched} and ships, but the folder holds test or evaluation data such as "
                    f"{inside[0]}; watch the files it reads")
            return
        if ships is not None:
            self._judge_data(why, [spelled, rel], listed, ships)
        if not fs.is_file(real):
            if declared:
                return
            raise Refusal(f"{why} lists {listed}, which is not a file here")
        if rel is not None:
            tracked = self.tracked.get(fl.fold(rel))
            if tracked is not None:
                self.report.repo_files.add(tracked)
                return
        if self._under(self.out_dirs, real):
            self.report.build_outputs.add(real)
            return
        if rel is None and self._under(self.outside_roots, real):
            self.report.outside += 1
            return
        if declared:
            return
        where = ("inside the repository but neither a tracked file" if rel is not None
                 else "outside the repository, neither under the cargo registry or toolchain")
        raise Refusal(f"{why} lists {listed} ({real}), which is {where} nor output of "
                      "one of this run's build scripts")


def _rerun_paths(text: str) -> list[str]:
    paths = []
    for line in text.splitlines():
        for prefix in ("cargo::rerun-if-changed=", "cargo:rerun-if-changed="):
            if line.startswith(prefix):
                paths.append(line[len(prefix):])
                break
    return paths


def check(messages: list[dict], *, metadata: dict, repo_root: str, tracked: list[str], globs,
          data_folders, exceptions, build: str, expect: list[str], outside_roots: list[str],
          fl: Flavour, fs: FileSystem) -> Report:
    """Judge one cargo run's messages. Problems land in the report;
    Refusal means no verdict. `build` names the run as an exception does."""
    report = Report()
    workspace_root, target_dir = metadata.get("workspace_root"), metadata.get("target_directory")
    for name, value in (("workspace root", workspace_root), ("target directory", target_dir)):
        if not isinstance(value, str) or fl.absolute(value) is None:
            raise Refusal(f"cargo metadata gave no absolute {name}: {value!r}")
    packages = {p.get("id"): p for p in metadata.get("packages", []) if isinstance(p, dict)}
    finished = [m for m in messages if m.get("reason") == "build-finished"]
    if len(finished) != 1 or finished[0].get("success") is not True:
        raise Refusal(f"cargo did not report one successful build ({finished!r})")
    repo_real = fs.realpath(repo_root)
    units: list[Unit] = []
    scripts: list[dict] = []
    for message in messages:
        reason = message.get("reason")
        if reason == "compiler-artifact":
            if message.get("fresh") is not True:
                target = message.get("target")
                name = target.get("name") if isinstance(target, dict) else target
                raise Refusal(
                    f"cargo rebuilt {message.get('package_id')} {name!r} "
                    "in the check's rerun, so the rerun is not the build the CI step made (an "
                    "environment, flag or toolchain change between the two steps); run the check "
                    "straight after its compile step, with the same command and environment")
            kind = classify(message)
            if kind == "third-party":
                manifest = message.get("manifest_path")
                if (not isinstance(manifest, str) or fl.absolute(manifest) is None
                        or fl.within(repo_real, fs.realpath(manifest)) is not None):
                    raise Refusal(f"{message['package_id']}: a registry or git package whose "
                                  f"manifest {manifest!r} is not outside the repository "
                                  "(vendored code is checked like local code: make it a path dependency)")
                report.third_party_units += 1
                continue
            package = packages.get(message["package_id"])
            if package is None or not isinstance(package.get("name"), str):
                raise Refusal(f"{message['package_id']}: a local package cargo metadata does "
                              "not list as a workspace member")
            if kind == "local-test":
                report.test_units += 1
            else:
                units.append(_unit(message, package["name"]))
        elif reason == "build-script-executed":
            if not isinstance(message.get("package_id"), str):
                raise Refusal(f"build-script-executed message without a package: {message!r}")
            if message["package_id"].startswith("path+file://"):
                scripts.append(message)
        elif reason not in ("compiler-message", "build-finished"):
            raise Refusal(f"cargo message reason {reason!r} is not one this check knows")
    if not units:
        raise Refusal("cargo reported no non-test unit of a local package")
    out_dirs = []
    for script in scripts:
        out_dir = script.get("out_dir")
        if not isinstance(out_dir, str) or fl.absolute(out_dir) is None:
            raise Refusal(f"{script['package_id']}: build script output directory {out_dir!r}")
        out_dirs.append(out_dir)
    judge = _Judge(repo_root=repo_root, tracked=tracked, globs=globs, data_folders=data_folders,
                   exceptions=exceptions, out_dirs=out_dirs, target_dir=target_dir,
                   outside_roots=outside_roots, fl=fl, fs=fs, report=report)
    shipped = {u.package_id: u.package for u in units if u.ships()}
    for unit in units:
        report.non_test_units += 1
        report.shipped_units += unit.ships()
        for path, info in _owned_depinfo(unit, fl, fs):
            for listed, absolute in _place(info.deps, unit, workspace_root, fl):
                judge.judge(listed, absolute, f"the non-test unit {unit.label()}",
                            ships=unit.package if unit.ships() else None)
    # Partial: a build script that declares what it reads. One that reads a
    # test-only file without declaring it is out of sight (module docstring).
    for script in scripts:
        package = packages.get(script["package_id"])
        manifest = package.get("manifest_path") if package else None
        if not isinstance(manifest, str):
            raise Refusal(f"{script['package_id']}: cargo metadata does not list its package")
        output = fl.join(fl.mod.dirname(script["out_dir"]), "output")
        text = fs.read_text(output)
        if text is None:
            raise Refusal(f"{script['package_id']}: build script output {output} is missing")
        report.build_scripts += 1
        for listed in _rerun_paths(text):
            absolute = fl.absolute(listed)
            path = absolute if absolute is not None else fl.join(fl.mod.dirname(manifest), listed)
            judge.judge(listed, path, f"the build script of {package['name']}", declared=True,
                        ships=shipped.get(script["package_id"]))
    # Only a run that builds the package's shipped lib or bin can show that an
    # exception is unused, and only the build it names, when it names one.
    built = {u.package for u in units if u.ships() and set(u.kinds) & (LIB_KINDS | {"bin"})}
    report.unused_exceptions += [
        f"SHIPPED_DATA names {path} for {package}, but this check passes without the entry "
        f"in this build ({build})"
        for (package, path), exception in sorted(exceptions.items())
        if package in built and exception.build in (None, build)
        and (package, path) not in judge.exceptions_used]
    seen = {u.package for u in units if set(u.kinds) & (LIB_KINDS | {"bin"})}
    missing = sorted(set(expect) - seen)
    if missing:
        raise Refusal(f"no non-test lib or bin unit of {', '.join(missing)} in this run "
                      "(--expect names packages the command builds)")
    return report


# --- the command line ----------------------------------------------------------

def _git(args: list[str], cwd: str) -> str:
    return subprocess.run(["git", *args], cwd=cwd, capture_output=True, check=True).stdout.decode("utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--cwd", default=".",
                        help="the compile step's working directory, where cargo and rustc run "
                             "(so the rerun sees its toolchain file and is fresh); the check's "
                             "own step runs from the repository root, as the batch harness reader requires")
    parser.add_argument("--expect", required=True,
                        help="comma-separated packages the command must build a non-test lib or bin of")
    parser.add_argument("command", nargs=argparse.REMAINDER,
                        help="-- cargo check|build ARGS (the CI step's own command)")
    args = parser.parse_args(argv)
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if command[:1] != ["cargo"] or len(command) < 2 or command[1] not in ("check", "build"):
        parser.error("the command must be `cargo check ...` or `cargo build ...`")
    if any(a.startswith("--message-format") for a in command):
        parser.error("leave --message-format to this check")
    expect = [p for p in args.expect.split(",") if p]
    manifest = []
    for i, a in enumerate(command):
        if a == "--manifest-path" and i + 1 < len(command):
            manifest = ["--manifest-path", command[i + 1]]
        elif a.startswith("--manifest-path="):
            manifest = [a]
    try:
        run = subprocess.run([*command, "--message-format=json"], stdout=subprocess.PIPE, cwd=args.cwd)
        if run.returncode != 0:
            raise Refusal(f"`{' '.join(command)}` exited {run.returncode}")
        messages = [json.loads(line) for line in run.stdout.decode("utf-8").splitlines() if line.strip()]
        metadata = json.loads(subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked", *manifest],
            stdout=subprocess.PIPE, check=True, cwd=args.cwd).stdout)
        odd = [m for m in messages if not isinstance(m, dict)]
        if odd or not isinstance(metadata, dict):
            raise Refusal(f"cargo printed JSON that is not an object: {(odd or [metadata])[0]!r:.200}")
        repo_root = _git(["rev-parse", "--show-toplevel"], args.cwd).strip()
        tracked = [p for p in _git(["ls-files", "-z"], repo_root).split("\0") if p]
        definition = Path(repo_root, reader.DEFINITION).read_text(encoding="utf-8")
        globs = reader.load_definition(definition)
        fl = Flavour(windows=os.name == "nt", casefold=os.name == "nt" or sys.platform == "darwin")
        # The only places outside the repository a local unit may read from.
        # Cargo resolves a relative CARGO_HOME against the directory it runs in.
        cargo_home = os.path.abspath(os.path.join(
            args.cwd, os.environ.get("CARGO_HOME") or str(Path.home() / ".cargo")))
        sysroot = subprocess.run(["rustc", "--print", "sysroot"], stdout=subprocess.PIPE,
                                 check=True, cwd=args.cwd).stdout.decode("utf-8").strip()
        roots = [os.path.join(cargo_home, "registry"), os.path.join(cargo_home, "git"), sysroot]
        report = check(messages, metadata=metadata, repo_root=repo_root, tracked=tracked,
                       globs=globs, data_folders=DATA_FOLDERS, exceptions=SHIPPED_DATA,
                       build=f"{sys.platform}: {' '.join(command)}", expect=expect,
                       outside_roots=roots, fl=fl, fs=FileSystem())
    except (Refusal, ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f"codeql_depinfo: REFUSED, no verdict: {error}", file=sys.stderr)
        return 2
    print(f"codeql_depinfo: `{' '.join(command)}`: {report.non_test_units} non-test units "
          f"({report.shipped_units} shipped) read {len(report.repo_files)} tracked files, "
          f"{len(report.build_outputs)} build-script outputs and {report.outside} registry or "
          "toolchain files; "
          f"{report.build_scripts} build scripts' declarations read; "
          f"{report.test_units} test units and {report.third_party_units} third-party units "
          "not checked")
    failed = False
    for problems, fix in (
            (report.problems,
             "a file a test-only glob matches is compiled into non-test "
             "code, so CodeQL's paths-ignore would hide production code: move the code "
             "out of the test-only file, or rename the file"),
            (report.data_problems,
             "a shipped program is built from test or evaluation data, so a cleanup of that "
             "folder would break it or change what it serves: keep a file the program needs beside "
             "the code that embeds it (as rust/daemon/src/mcp/tools.jsonl is), read test data only "
             "in a #[cfg(test)] module, stop a build script watching a file it does not read, or, "
             "if the file must stay where it is, name it with the reason in SHIPPED_DATA in "
             "ops/codeql_depinfo.py"),
            (report.unused_exceptions,
             "in ops/codeql_depinfo.py, delete an entry that no build needs; if only some builds "
             "read the file (one platform, feature or profile), set the entry's `build` to one CI "
             "build that does, spelled as in the line above")):
        for problem in problems:
            print(f"codeql_depinfo: FAIL: {problem}", file=sys.stderr)
        if problems:
            print(f"codeql_depinfo: {fix}", file=sys.stderr)
            failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
