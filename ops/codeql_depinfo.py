"""Prove from the compiler's own records that no test-only file reaches a
non-test Rust build.

`.github/codeql/test-only-paths.json` names the files CodeQL skips as test
code, and `tests/test_codeql_test_code.py` checks each Rust one by reading
source as text. A text reader cannot see every way a file gets compiled
(a procedural macro emitting `include!`, macro indirection), so this check
asks the compiler instead: rustc writes dep-info (a `.d` file) listing
every source file a compilation unit read, whatever produced the edge.

Run it with the exact cargo command a CI step has just run:

    python ops/codeql_depinfo.py --expect pseudolife-stdio,pseudolife-daemon \\
        -- cargo check --locked --all-targets -j 4

It reruns that command with `--message-format=json` (every unit is fresh,
so this takes about a second), takes the units cargo reports, and for each
non-test unit of a local package (a lib, bin, proc-macro or build script
not compiled as a test) reads that unit's dep-info. It fails when any file
listed there matches a test-only glob, and when a build script of the run
declares a test-only file in `cargo:rerun-if-changed`.

It fails closed: it refuses, rather than passes, on a unit it cannot
classify, a unit with no dep-info it can prove is that unit's, a dep-info
line it cannot parse, a listed file that does not exist, a file inside the
repository that is neither tracked nor in one of the run's build-script
output directories, a failed build, or an expected package with no
non-test unit. Files outside the repository (the registry, the toolchain)
are not test-only files and are not checked.

What it cannot see: configurations no CI step runs it on, and a build
script that copies a test-only file into its output directory without
declaring it (the dep-info then names the copy). Standard library only;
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
        """`path` relative to `root` as a POSIX path, or None outside it."""
        root_f, path_f = self.fold(self.normpath(root)), self.fold(self.normpath(path))
        prefix = root_f.rstrip(self.sep) + self.sep
        if not path_f.startswith(prefix):
            return None
        rel = self.normpath(path)[len(prefix):]
        return rel.replace("\\", "/") if self.windows else rel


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
_HASH = re.compile(r"[0-9a-f]{16}")


@dataclass
class Unit:
    package_id: str
    package: str
    kinds: list[str]
    name: str
    src_path: str
    manifest_path: str
    filenames: list[str]

    def label(self) -> str:
        return f"{self.package} {'/'.join(self.kinds)} {self.name}"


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


def _unit(message: dict) -> Unit:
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
    package = message["package_id"].rsplit("#", 1)[-1].split("@", 1)[0]
    return Unit(message["package_id"], package, target["kind"], target["name"],
                target["src_path"], message["manifest_path"], filenames)


# --- the check ---------------------------------------------------------------

@dataclass
class Report:
    problems: list[str] = field(default_factory=list)
    non_test_units: int = 0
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
    def __init__(self, *, repo_root: str, tracked: list[str], globs, out_dirs: list[str],
                 fl: Flavour, fs: FileSystem, report: Report):
        self.repo_root = fs.realpath(repo_root)
        self.fl, self.fs, self.globs, self.report = fl, fs, globs, report
        self.out_dirs = [fs.realpath(d) for d in out_dirs]
        self.tracked: dict[str, str] = {}
        for path in tracked:
            key = fl.fold(path)
            if key in self.tracked:
                raise Refusal(f"tracked files {self.tracked[key]!r} and {path!r} differ only "
                              "in case, which this platform cannot tell apart")
            self.tracked[key] = path

    def judge(self, listed: str, path: str, why: str, *, strict: bool = True) -> None:
        """One file a non-test unit read (or a build script declared)."""
        fl, fs = self.fl, self.fs
        lexical = fl.within(self.repo_root, path)
        if lexical is not None and reader.matching_glob(self.globs, lexical):
            self.report.problems.append(f"{why} reads {lexical} (listed as {listed}), "
                                        "which a test-only glob matches")
            return
        real = fs.realpath(path)
        if not fs.is_file(real):
            if strict:
                raise Refusal(f"{why} lists {listed}, which is not a file here")
            return
        rel = fl.within(self.repo_root, real)
        if rel is None:
            self.report.outside += 1
            return
        tracked = self.tracked.get(fl.fold(rel))
        if tracked is None:
            if any(fl.within(d, real) is not None for d in self.out_dirs):
                self.report.build_outputs.add(rel)
                return
            if strict:
                raise Refusal(f"{why} lists {listed}, which is inside the repository but "
                              "neither a tracked file nor build-script output of this run")
            return
        self.report.repo_files.add(tracked)
        glob = reader.matching_glob(self.globs, tracked)
        if glob:
            self.report.problems.append(f"{why} reads {tracked} (listed as {listed}), which "
                                        f"the test-only glob {glob.glob} matches")


def _rerun_paths(text: str) -> list[str]:
    paths = []
    for line in text.splitlines():
        for prefix in ("cargo::rerun-if-changed=", "cargo:rerun-if-changed="):
            if line.startswith(prefix):
                paths.append(line[len(prefix):])
                break
    return paths


def check(messages: list[dict], *, metadata: dict, repo_root: str, tracked: list[str], globs,
          expect: list[str], fl: Flavour, fs: FileSystem) -> Report:
    """Judge one cargo run's messages. Problems land in the report;
    Refusal means no verdict."""
    report = Report()
    workspace_root = metadata.get("workspace_root")
    if not isinstance(workspace_root, str) or fl.absolute(workspace_root) is None:
        raise Refusal(f"cargo metadata gave no absolute workspace root: {workspace_root!r}")
    manifests = {p.get("id"): p.get("manifest_path") for p in metadata.get("packages", [])}
    finished = [m for m in messages if m.get("reason") == "build-finished"]
    if len(finished) != 1 or finished[0].get("success") is not True:
        raise Refusal(f"cargo did not report one successful build ({finished!r})")
    units: list[Unit] = []
    scripts: list[dict] = []
    for message in messages:
        reason = message.get("reason")
        if reason == "compiler-artifact":
            kind = classify(message)
            if kind == "third-party":
                report.third_party_units += 1
            elif kind == "local-test":
                report.test_units += 1
            else:
                units.append(_unit(message))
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
    judge = _Judge(repo_root=repo_root, tracked=tracked, globs=globs, out_dirs=out_dirs,
                   fl=fl, fs=fs, report=report)
    for unit in units:
        report.non_test_units += 1
        for path, info in _owned_depinfo(unit, fl, fs):
            for listed, absolute in _place(info.deps, unit, workspace_root, fl):
                judge.judge(listed, absolute, f"the non-test unit {unit.label()}")
    # Partial: a build script that declares the file it reads. One that reads
    # a test-only file without declaring it is out of sight (module docstring).
    for script in scripts:
        manifest = manifests.get(script["package_id"])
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
            if fs.is_dir(fs.realpath(path)):
                continue
            judge.judge(listed, path, f"the build script of {script['package_id']}", strict=False)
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
        run = subprocess.run([*command, "--message-format=json"], stdout=subprocess.PIPE)
        if run.returncode != 0:
            raise Refusal(f"`{' '.join(command)}` exited {run.returncode}")
        messages = [json.loads(line) for line in run.stdout.decode("utf-8").splitlines() if line.strip()]
        metadata = json.loads(subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked", *manifest],
            stdout=subprocess.PIPE, check=True).stdout)
        repo_root = _git(["rev-parse", "--show-toplevel"], os.getcwd()).strip()
        tracked = [p for p in _git(["ls-files", "-z"], repo_root).split("\0") if p]
        definition = Path(repo_root, reader.DEFINITION).read_text(encoding="utf-8")
        globs = reader.load_definition(definition)
        fl = Flavour(windows=os.name == "nt", casefold=os.name == "nt" or sys.platform == "darwin")
        report = check(messages, metadata=metadata, repo_root=repo_root, tracked=tracked,
                       globs=globs, expect=expect, fl=fl, fs=FileSystem())
    except (Refusal, ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f"codeql_depinfo: REFUSED, no verdict: {error}", file=sys.stderr)
        return 2
    print(f"codeql_depinfo: `{' '.join(command)}`: {report.non_test_units} non-test units "
          f"read {len(report.repo_files)} tracked files and {len(report.build_outputs)} "
          f"build-script outputs; {report.build_scripts} build scripts' declarations read; "
          f"{report.test_units} test units and {report.third_party_units} third-party units "
          "not checked")
    if report.problems:
        for problem in report.problems:
            print(f"codeql_depinfo: FAIL: {problem}", file=sys.stderr)
        print("codeql_depinfo: a file a test-only glob matches is compiled into non-test "
              "code, so CodeQL's paths-ignore would hide production code: move the code "
              "out of the test-only file, or rename the file", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
