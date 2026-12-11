"""Keep third-party code in CI pinned, and move the pins on purpose.

Any process on a hosted runner can write Actions caches in its run's scope,
and a run on the default branch writes caches that every branch restores.
So code that reaches a workflow by a reference someone else can move (an
action tag, an unpinned ``pip install``, an unchecked download) is pinned:

- every ``uses:`` names a full 40-character commit sha, with the ref it
  stood for in a trailing comment (``@<sha> # v4``); a local ``./`` action
  is pinned by construction, and a ``docker://`` image is refused;
- every ``pip install`` reads only requirement files, with a literal
  ``--require-hashes`` and a ``--hash`` on every requirement, except the
  three exact-pinned files ``ACCEPTED_GAP_FILES`` names, installed in a
  command of their own;
- a download or remote fetch in a ``run:`` script is one ``FETCHES``
  lists for that step, and a download is checked there against the sha256
  ``FETCHES`` records;
- the installers that fetch by a moving name (``npx``, ``npm install``,
  ``cargo install``, ``go install``, ``uv pip``, ``pipx``) are refused.

The guard reads the parsed workflow (each job's and step's ``uses:`` and
each ``run:`` script, split into shell commands) and refuses what it does
not recognise as pinned. ``tests/test_workflow_pins.py`` runs it in the
``guards`` job, offline.

Its boundary is the workflow text. It does not follow a script a ``run:``
step calls (``python rust/ci/stress.py``, ``ops/acceptance/hosted.py``),
so what those fetch is pinned, or not, by their own code; it does not pin
container images (``services:``, ``container:``, Dockerfiles, ``docker
run``), the Python minor version ``setup-python`` installs, or the Rust
toolchain ``rustup`` installs; and it does not check that the hashed
closures are complete, which the hash-checked install itself refuses.

Moving a pin is this script's other job. It reads the network only when
asked, and never commits or pushes:

    python rust/ci/workflow_pins.py check
        the guard's findings for this checkout (offline)
    python rust/ci/workflow_pins.py report
        each pinned action's sha and what its commented ref resolves to
        now (GitHub API), and each hashed requirement's version, PyPI's
        newest version and whether PyPI's files for the pinned version
        still have the pinned hashes
    python rust/ci/workflow_pins.py write --action actions/checkout@v5
        point every use of that action at the commit v5 resolves to now
    python rust/ci/workflow_pins.py write --refresh-actions
        re-resolve every action's commented ref (a moved tag)
    python rust/ci/workflow_pins.py write --requirement psycopg==3.3.10
        set that version, with PyPI's hashes, wherever a hashed file pins it
    python rust/ci/workflow_pins.py write --hash-file rust/ci/requirements-x.txt
        (re)write the hashes of every requirement in that file from PyPI

A ``write`` prints each change it made. A changed requirement can need
another dependency version; the hash-checked install in CI refuses a
closure that is incomplete, so run the jobs that install the file.
``GITHUB_TOKEN`` or ``GH_TOKEN``, when set, raises the GitHub API's rate
limit; it is sent only to api.github.com and never printed.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import sys
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"

# Exact-pinned files installed without hashes: an accepted gap, because their
# dependencies resolve freely and hashing them means locking every platform's
# closure. Every line still pins one version with ==.
ACCEPTED_GAP_FILES = frozenset({
    "rust/ci/requirements-tests.txt",
    "rust/ci/requirements-harness.txt",
    "rust/ci/requirements-evals.txt",
})

SHA = re.compile(r"[0-9a-f]{40}")
ACTION = re.compile(r"(?P<action>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(?:/[^@\s]+)?)@(?P<ref>[^@\s]+)")
COMMENT = re.compile(r"\s+#\s*(?P<ref>\S+)\s*$")
HASH = re.compile(r"--hash=sha256:(?P<digest>[0-9a-f]{64})")
REQUIREMENT = re.compile(
    r"(?P<name>[A-Za-z0-9][A-Za-z0-9._-]*)(?P<extras>\[[A-Za-z0-9._,-]+\])?"
    r"==(?P<version>[A-Za-z0-9][A-Za-z0-9.+!_-]*)"
    r"(?:\s*;\s*(?P<marker>.+?))?\s*$")
SEPARATOR = set(";&|(){}")
INTERPRETER_OPTION = re.compile(r"-[A-Za-z]+")
PRINTERS = {"echo", "printf", "write-host", "write-output", "write-error", "write-warning", "write-verbose",
            "write-information", "throw"}
WRAPPERS = {"sudo", "env", "time", "exec", "command", "nice", "nohup"}
PIP_FLAGS = {"--require-hashes", "--no-compile", "-q", "--quiet", "-qq", "--disable-pip-version-check",
             "--no-deps", "--no-cache-dir", "--progress-bar=off"}


@dataclass(frozen=True)
class Finding:
    file: str
    line: int
    reason: str
    fix: str

    def __str__(self) -> str:
        return f"{self.file}:{self.line}: {self.reason}. Fix: {self.fix}"


@dataclass
class Requirement:
    name: str
    extras: str
    version: str
    marker: str | None
    hashes: list[str]
    line: int
    start: int  # first and last physical line (0-based), for rewriting
    end: int

    @property
    def key(self) -> str:
        return canonical(self.name)


@dataclass
class RequirementFile:
    requirements: list[Requirement] = field(default_factory=list)
    errors: list[tuple[int, str]] = field(default_factory=list)


def canonical(name: str) -> str:
    return re.sub(r"[-_.]+", "-", name).lower()


# --- Requirement files -----------------------------------------------------

def _logical_lines(text: str):
    """(first line 0-based, last line 0-based, text) per logical line, with
    backslash continuations joined and comments dropped as pip drops them."""
    lines = text.splitlines()
    index = 0
    while index < len(lines):
        start, parts = index, []
        while True:
            raw = re.sub(r"(^|\s)#.*$", "", lines[index]).rstrip()
            if raw.endswith("\\"):
                parts.append(raw[:-1])
                if index + 1 >= len(lines):
                    break
                index += 1
                continue
            parts.append(raw)
            break
        joined = " ".join(part.strip() for part in parts).strip()
        if joined:
            yield start, index, joined
        index += 1


def parse_requirements(text: str) -> RequirementFile:
    parsed = RequirementFile()
    for start, end, line in _logical_lines(text):
        hashes = HASH.findall(line)
        rest = HASH.sub("", line).strip()
        if rest.startswith("-") or "--" in rest:
            parsed.errors.append((start + 1, f"option {rest.split()[0]!r} is not a pinned requirement"))
            continue
        match = REQUIREMENT.fullmatch(rest)
        if not match:
            parsed.errors.append((start + 1, f"{rest!r} does not pin one version with =="))
            continue
        marker = match["marker"].strip() if match["marker"] else None
        parsed.requirements.append(Requirement(match["name"], match["extras"] or "", match["version"], marker,
                                               hashes, start + 1, start, end))
    return parsed


def format_requirement(requirement: Requirement) -> list[str]:
    head = f"{requirement.name}{requirement.extras}=={requirement.version}"
    if requirement.marker:
        head += f" ; {requirement.marker}"
    if not requirement.hashes:
        return [head]
    lines = [head + " \\"]
    for index, digest in enumerate(requirement.hashes):
        tail = " \\" if index < len(requirement.hashes) - 1 else ""
        lines.append(f"    --hash=sha256:{digest}{tail}")
    return lines


def rewrite_requirements(text: str, replace) -> str:
    """Apply ``replace(requirement) -> Requirement | None`` to each pinned
    requirement and keep every other line as it was."""
    lines = text.splitlines()
    newline = "\r\n" if "\r\n" in text else "\n"
    parsed = parse_requirements(text)
    for requirement in reversed(parsed.requirements):
        new = replace(requirement)
        if new is not None:
            lines[requirement.start:requirement.end + 1] = format_requirement(new)
    return newline.join(lines) + (newline if text.endswith("\n") or not text else "")


# --- Workflows -------------------------------------------------------------

@dataclass(frozen=True)
class Fetch:
    """A network read a ``run:`` script may make. ``sha256`` lists the
    digests the script must check when it fetches code or a tool."""
    reason: str
    sha256: tuple[str, ...] = ()


# Every network read in a run: script other than pip (checked above), a
# `gh api` read and a probe of a loopback service the job started. Keyed by
# (workflow, job id, step name, command); anything else is refused.
NEXTEST_SHA256 = (
    # cargo-nextest-0.9.146-x86_64-pc-windows-msvc.zip and
    # -x86_64-unknown-linux-gnu.tar.gz: the digests GitHub lists for the
    # release assets, equal to what get.nexte.st/0.9.146/<os> served on
    # 12 December 2026.
    "0fa689815c8157e4633225b6b173184b3d546eb6ffb754c3d0e6ea5973284a20",
    "682c21b777c333e96fd532e114d3a5a894e0729ab88d94c0a9f20f8419695428",
)
NEXTEST = Fetch("nextest 0.9.146 release archive, checked against its pinned SHA-256", NEXTEST_SHA256)
OWN_REPOSITORY = Fetch("this repository's own commits")
FETCHES = {
    (".github/workflows/rust.yml", "rust", "Install pinned nextest in the runner temporary directory",
     "invoke-webrequest"): NEXTEST,
    (".github/workflows/rust.yml", "stress-build", "Install pinned nextest in the runner temporary directory",
     "invoke-webrequest"): NEXTEST,
    (".github/workflows/rust.yml", "stress", "Install pinned nextest in the runner temporary directory",
     "invoke-webrequest"): NEXTEST,
    (".github/workflows/ci.yml", "scope", "Classify the change", "git"): OWN_REPOSITORY,
    (".github/workflows/hosted-acceptance.yml", "acceptance", "Fetch observation tooling anonymously",
     "git"): OWN_REPOSITORY,
    (".github/workflows/hosted-acceptance.yml", "summary", "Fetch summary tooling anonymously",
     "git"): OWN_REPOSITORY,
    (".github/workflows/release.yml", "images", "Check the pg image keeps the banks' collation libraries",
     "docker"): Fetch("the PostgreSQL images this repository publishes, by tag (an accepted gap: images)"),
}
DOWNLOADERS = {"curl", "wget", "invoke-webrequest", "iwr", "invoke-restmethod", "irm", "start-bitstransfer"}
LOOPBACK = re.compile(r"(?i)^(?:https?://)?(?:127\.\d+\.\d+\.\d+|localhost|\[::1\])(?::\d+)?(?:/.*)?$")
SHELL_KEYWORDS = {"if", "then", "else", "elif", "do", "while", "until", "!", "foreach", "for"}


def _mapping(node) -> dict:
    if not isinstance(node, yaml.MappingNode):
        return {}
    return {key.value: value for key, value in node.value if isinstance(key, yaml.ScalarNode)}


def _scalar(node) -> str | None:
    return node.value if isinstance(node, yaml.ScalarNode) else None


def _working_directory(node) -> str | None:
    return _scalar(_mapping(_mapping(_mapping(node).get("defaults")).get("run")).get("working-directory"))


@dataclass
class Script:
    text: str
    node: yaml.ScalarNode
    shell: str | None
    directory: str
    job: str = ""
    step: str = ""


@dataclass
class Uses:
    value: str
    node: yaml.ScalarNode


def workflow_parts(text: str):
    """Every ``uses:`` and ``run:`` of a workflow, from its parsed nodes, in
    job and step order."""
    root = yaml.compose(text, Loader=yaml.SafeLoader)
    workflow = _mapping(root)
    top_directory = _working_directory(root) or "."
    top_shell = _scalar(_mapping(_mapping(workflow.get("defaults")).get("run")).get("shell"))
    uses, scripts = [], []
    for job_id, job_node in _mapping(workflow.get("jobs")).items():
        job = _mapping(job_node)
        if isinstance(job.get("uses"), yaml.ScalarNode):
            uses.append(Uses(job["uses"].value, job["uses"]))
        job_directory = _working_directory(job_node) or top_directory
        job_shell = _scalar(_mapping(_mapping(job.get("defaults")).get("run")).get("shell")) or top_shell
        steps = job.get("steps")
        for index, step_node in enumerate(steps.value if isinstance(steps, yaml.SequenceNode) else [], 1):
            step = _mapping(step_node)
            if isinstance(step.get("uses"), yaml.ScalarNode):
                uses.append(Uses(step["uses"].value, step["uses"]))
            if isinstance(step.get("run"), yaml.ScalarNode):
                name = _scalar(step.get("name")) or _scalar(step.get("id")) or f"step {index}"
                scripts.append(Script(step["run"].value, step["run"], _scalar(step.get("shell")) or job_shell,
                                      _scalar(step.get("working-directory")) or job_directory, job_id, name))
    return uses, scripts


def pinned_action(uses) -> str | None:
    """The action a parsed `uses:` value runs when it is pinned to a full
    commit sha (`owner/repo[/path]@<40 lowercase hex>`), else None: tests ask
    which action a step runs through this, and the pin itself is this guard's."""
    match = ACTION.fullmatch(uses.strip()) if isinstance(uses, str) else None
    return match["action"] if match and SHA.fullmatch(match["ref"]) else None


def uses_action(step, name: str) -> bool:
    """Whether a parsed workflow step runs action `name` pinned by full sha;
    the name alone, a tag or a short sha never matches."""
    return isinstance(step, dict) and pinned_action(step.get("uses")) == name


def check_uses(item: Uses, source_lines: list[str], file: str) -> list[Finding]:
    value, line = item.value.strip(), item.node.start_mark.line + 1
    if value.startswith("./"):
        return []
    if value.startswith("docker://"):
        return [Finding(file, line, f"`uses: {value}` runs a container image, which this guard does not pin",
                        "use an action pinned by commit sha, or run the image in a step that checks its digest")]
    match = ACTION.fullmatch(value)
    if not match:
        return [Finding(file, line, f"`uses: {value}` is not an owner/repo@ref reference this guard recognises",
                        "use owner/repo[/path]@<40-character commit sha> # <tag>, or a local ./ path")]
    ref = match["ref"]
    if not SHA.fullmatch(ref):
        if re.fullmatch(r"[0-9a-fA-F]{7,39}", ref):
            why = "a short sha, which can match a different commit later"
        elif len(ref) == 40:
            why = "40 characters but not a lowercase hexadecimal commit sha"
        elif re.fullmatch(r"v?\d+(\.\d+)*", ref):
            why = "a version tag, which its owner can move"
        else:
            why = "a branch or tag name, which its owner can move"
        return [Finding(file, line, f"`uses: {value}` references {why}",
                        f"run `python rust/ci/workflow_pins.py write --action {match['action']}@{ref}`, "
                        f"which writes @<commit sha> # {ref}")]
    tail = source_lines[item.node.end_mark.line][item.node.end_mark.column:]
    if not COMMENT.fullmatch(tail):
        return [Finding(file, line, f"`uses: {value}` has no trailing comment naming the ref it was pinned from",
                        "end the line with `# <tag or branch>` (e.g. `# v4`) so the pin can be moved later")]
    return []


def _physical_line(script: Script, source_lines: list[str], index: int, needle: str) -> int:
    """The 1-based file line of a script's logical line ``index``."""
    start = script.node.start_mark.line
    if script.node.style == "|":
        return start + 2 + index
    end = script.node.end_mark.line
    for number in range(start, min(end + 1, len(source_lines))):
        if needle and needle in source_lines[number]:
            return number + 1
    return start + 1


def _script_lines(text: str):
    """(index of first physical line, command text) with comment lines
    skipped and backslash or backtick continuations joined. The body of each
    ``$(...)`` is yielded again as a line of its own, so a command inside a
    substitution is seen too."""
    pending, start = "", 0
    for index, raw in enumerate(text.splitlines()):
        stripped = raw.strip()
        if stripped.startswith("#") and not pending:
            continue
        if not pending:
            start = index
        line = pending + ("" if stripped.startswith("#") else stripped)
        if line.endswith(("\\", "`")) and not line.endswith("``"):
            pending = line[:-1] + " "
            continue
        pending = ""
        if line:
            yield start, line
            for inner in _substitutions(line):
                yield start, inner
    if pending:
        yield start, pending


def _substitutions(line: str):
    """The text of every ``$(...)`` in a line, nested ones included."""
    position = 0
    while (begin := line.find("$(", position)) >= 0:
        depth, index = 0, begin + 1
        while index < len(line):
            depth += {"(": 1, ")": -1}.get(line[index], 0)
            if depth == 0:
                break
            index += 1
        inner = line[begin + 2:index]
        yield inner
        yield from _substitutions(inner)
        position = begin + 2


def _segments(line: str):
    lexer = shlex.shlex(line, posix=True, punctuation_chars=";&|(){}")
    lexer.whitespace_split = True
    lexer.commenters = "#"
    segment = []
    for token in lexer:
        if token and set(token) <= SEPARATOR:
            if segment:
                yield segment
            segment = []
        else:
            segment.append(token)
    if segment:
        yield segment


def _command(segment: list[str]) -> tuple[str, list[str]]:
    words = list(segment)
    while words and (re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", words[0])
                     or words[0].lower() in WRAPPERS | SHELL_KEYWORDS):
        wrapper = words.pop(0).lower() in WRAPPERS
        while wrapper and words and words[0].startswith("-"):
            words.pop(0)
    if not words:
        return "", []
    name = PurePosixPath(words[0].replace("\\", "/")).name.lower()
    return re.sub(r"\.exe$", "", name), words[1:]


def _interpreter(segment: list[str]) -> str:
    """Which Python environment a pip call installs into: the variable that
    names a venv's interpreter, or the job's own Python."""
    words = [word for word in segment if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", word)]
    first = words[0] if words else ""
    return first if first.startswith("$") else "python"


def _pip_arguments(command: str, arguments: list[str]) -> list[str] | None:
    """The arguments after ``pip`` when the command runs pip, else None."""
    if re.fullmatch(r"pip(\d+(\.\d+)*)?", command):
        return arguments
    index = 0
    while index < len(arguments):
        word = arguments[index]
        if word == "-m":
            return arguments[index + 2:] if arguments[index + 1:index + 2] == ["pip"] else None
        if word in ("-X", "-W"):
            index += 2
            continue
        if not INTERPRETER_OPTION.fullmatch(word):
            return None
        index += 1
    return None


@dataclass
class PipInstall:
    """One pinned pip install: its environment and files, in step order."""
    environment: str
    files: list[str]
    hashed: bool
    line: int


def check_pip(arguments: list[str], directory: str, root: Path) -> tuple[str, str] | list[str] | None:
    """(reason, fix) when this pip call is not pinned; the installed files
    when it installs pinned files; None when it installs nothing."""
    words = list(arguments)
    leading = []
    while words and words[0].startswith("-"):
        leading.append(words.pop(0))
    if not words or words[0] not in ("install", "download", "wheel"):
        return None
    for option in leading:
        if option not in PIP_FLAGS:
            return (f"pip option {option!r} before the command is not one this guard recognises",
                    "drop it, or teach rust/ci/workflow_pins.py why it is safe")
    files, require_hashes, index = [], False, 1
    while index < len(words):
        word = words[index]
        if word in ("-r", "--requirement"):
            if index + 1 >= len(words):
                return ("`-r` names no file", "give each -r one requirement file")
            files.append(words[index + 1])
            index += 2
            continue
        if word.startswith(("-r=", "--requirement=")):
            files.append(word.split("=", 1)[1])
        elif word == "--require-hashes":
            require_hashes = True
        elif word in ("-U", "--upgrade", "--upgrade-strategy", "-e", "--editable", "-c", "--constraint"):
            return (f"pip {words[0]} {word} installs something no hash pins",
                    "install from a requirement file with --require-hashes; leave pip at the version "
                    "setup-python provides")
        elif word.startswith("-"):
            if word not in PIP_FLAGS:
                return (f"pip option {word!r} is not one this guard recognises",
                        "drop it, or teach rust/ci/workflow_pins.py why it is safe")
        else:
            return (f"pip {words[0]} {word!r} names a package on the command line, where no hash can pin it",
                    "move it, with its whole dependency closure, into a requirement file with --hash lines "
                    "(`python rust/ci/workflow_pins.py write --hash-file <file>`) and install that with "
                    "--require-hashes")
        index += 1
    if not files:
        return (f"pip {words[0]} installs nothing from a requirement file",
                "install from a requirement file with --require-hashes")
    relative = [PurePosixPath(directory) / file for file in files]
    resolved = [str(PurePosixPath(*[part for part in path.parts if part != "."])) for path in relative]
    gap = [file for file in resolved if file in ACCEPTED_GAP_FILES]
    for file in resolved:
        path = root / file
        if not path.is_file():
            return (f"requirement file {file} does not exist", "point -r at the checked-in file")
        parsed = parse_requirements(path.read_text(encoding="utf-8"))
        if parsed.errors:
            number, why = parsed.errors[0]
            return (f"{file}:{number}: {why}", "pin one exact version per line, with its --hash lines")
        if file in ACCEPTED_GAP_FILES:
            continue
        unhashed = [requirement.name for requirement in parsed.requirements if not requirement.hashes]
        if unhashed:
            return (f"{file} pins {', '.join(unhashed)} without a hash",
                    f"run `python rust/ci/workflow_pins.py write --hash-file {file}`")
        if not parsed.requirements:
            return (f"{file} pins nothing", "list the pinned requirements, with hashes")
    if gap and len(gap) != len(resolved):
        return ("one pip command mixes hashed files with unhashed ones, which pip refuses in hash mode",
                "install the hashed files in a pip command of their own, before the others")
    if gap:
        if require_hashes:
            return ("--require-hashes with files that carry no hashes", "drop --require-hashes from this command")
        return resolved
    if not require_hashes:
        return ("pip installs hashed files without --require-hashes, so a file that loses a hash is "
                "installed unchecked", "add --require-hashes to this command")
    return resolved


def _fetch(command: str, arguments: list[str]) -> str | None:
    """Why this command reads the network, or None when it does not (or
    only reads the GitHub API or a loopback service)."""
    first = arguments[0].lower() if arguments else ""
    if command in DOWNLOADERS:
        urls = [word for word in arguments if "://" in word or LOOPBACK.match(word)]
        if urls and all(LOOPBACK.match(url) for url in urls):
            return None
        return f"`{command}` downloads from the network"
    if command == "gh":
        if first == "api":
            fields = {"-f", "-F", "--field", "--raw-field", "--input"}
            methods = {arguments[i + 1].upper() for i, word in enumerate(arguments[:-1]) if word in ("-X", "--method")}
            if not fields & set(arguments) and methods <= {"GET"}:
                return None
            return "`gh api` with a method or fields writes through the API"
        return f"`gh {first}` reads from GitHub"
    if command == "git" and first in ("fetch", "pull", "ls-remote", "submodule", "remote"):
        return f"`git {first}` reads from a remote"
    if command == "docker" and first == "pull":
        return "`docker pull` fetches an image"
    return None


def _moving_installer(command: str, arguments: list[str]) -> str | None:
    first = arguments[0] if arguments else ""
    if command in ("npx", "pipx", "bunx"):
        return f"`{command}` runs a package by a name its registry can move"
    if command == "npm" and first in ("install", "i", "add", "exec", "x"):
        return f"`npm {first}` resolves packages outside package-lock.json"
    if command in ("pnpm", "yarn") and first in ("dlx", "add", "global"):
        return f"`{command} {first}` resolves packages outside the lock file"
    if command == "uv" and first in ("pip", "tool", "run"):
        return f"`uv {first}` installs packages this guard cannot check"
    if command == "cargo" and first == "install":
        return "`cargo install` fetches a crate by name from the registry"
    if command == "go" and first in ("install", "get", "run"):
        return f"`go {first}` fetches a module by a name its owner can move"
    if command == "git" and first == "clone":
        return "`git clone` takes a branch its owner can move"
    return None


def check_script(script: Script, source_lines: list[str], file: str, root: Path,
                 installs: list[PipInstall] | None = None) -> list[Finding]:
    findings = []
    if script.shell and script.shell.split()[0] not in ("bash", "sh", "pwsh", "powershell", "cmd"):
        for index, line in enumerate(script.text.splitlines()):
            if re.search(r"\bpip3?\b|\bcurl\b|\bwget\b|urlretrieve|urlopen|requests\.get", line):
                findings.append(Finding(file, _physical_line(script, source_lines, index, line.strip()),
                                        f"a {script.shell} step mentions an install or download this guard "
                                        "cannot read", "do it in a bash or pwsh step"))
        return findings
    for index, line in _script_lines(script.text):
        try:
            segments = list(_segments(line))
        except ValueError:
            if re.search(r"\bpip3?\b|-m\s+pip\b|\bnpx\b|\bcurl\b|\bwget\b|Invoke-WebRequest|\bgh\b", line, re.I):
                findings.append(Finding(file, _physical_line(script, source_lines, index, line[:40]),
                                        "a command here cannot be split into words, so a pip call or download "
                                        "in it cannot be checked", "rewrite the line with balanced quotes"))
            continue
        for segment in segments:
            command, arguments = _command(segment)
            if not command or command in PRINTERS:
                continue
            where = _physical_line(script, source_lines, index, segment[0])
            pip = _pip_arguments(command, arguments)
            if pip is not None:
                result = check_pip(pip, script.directory, root)
                if isinstance(result, tuple):
                    findings.append(Finding(file, where, *result))
                elif result and installs is not None:
                    installs.append(PipInstall(_interpreter(segment), result,
                                               not any(f in ACCEPTED_GAP_FILES for f in result), where))
                continue
            moving = _moving_installer(command, arguments)
            if moving:
                findings.append(Finding(file, where, moving,
                                        "install from a lock file (npm ci, cargo --locked) or a download "
                                        "checked against a sha256 in the same script"))
                continue
            fetch = _fetch(command, arguments)
            if fetch:
                findings.extend(_check_fetch(script, file, where, command, fetch))
    return findings


def _check_fetch(script: Script, file: str, where: int, command: str, why: str) -> list[Finding]:
    allowed = FETCHES.get((file, script.job, script.step, command))
    if allowed is None:
        return [Finding(file, where, f"{why} in job {script.job!r}, step {script.step!r}, which "
                                     "rust/ci/workflow_pins.py FETCHES does not list",
                        "fetch code or tools only by a URL whose download the script checks against a "
                        "literal sha256, and list the step in FETCHES with its reason and digests")]
    checked = re.search(r"(?i)\b(?:Get-FileHash|sha256sum|shasum)\b", script.text)
    missing = [digest for digest in allowed.sha256 if digest not in script.text]
    if allowed.sha256 and (missing or not checked):
        return [Finding(file, where, f"{why}, and the script does not check it against "
                                     f"{', '.join(missing) or 'its listed sha256'}",
                        "compare the download's SHA-256 (Get-FileHash, sha256sum) with the digests FETCHES "
                        "lists before using it")]
    return []


@dataclass(frozen=True)
class Replacement:
    """An unhashed install allowed to replace a hashed one: (workflow, job,
    package, hashed file, its version, gap file, its version)."""
    workflow: str
    job: str
    package: str
    hashed_file: str
    hashed_version: str
    gap_file: str
    gap_version: str


# The one replacement allowed. On a cargo stress selection that needs
# PostgreSQL, the stress job installs requirements-mcp.txt (cryptography
# 51.0.1, as mcp 2.2.0 resolves it) and then requirements-harness.txt, whose
# exact pin 51.0.0 replaces it, exactly as before hashes. Aligning the two is a
# version move, a separate change. Any other file, version or job is refused.
REPLACEMENTS = frozenset({
    Replacement(".github/workflows/rust.yml", "stress", "cryptography",
                "rust/ci/requirements-mcp.txt", "51.0.1", "rust/ci/requirements-harness.txt", "51.0.0"),
})


def check_versions(installs: list[PipInstall], file: str, job: str, root: Path,
                   used: set | None = None) -> list[Finding]:
    """An unhashed install never replaces a package a hashed install in the
    same job and Python environment put there earlier, unless REPLACEMENTS
    names that exact pair."""
    findings, hashed = [], {}
    for install in installs:
        for name in install.files:
            requirements = parse_requirements((root / name).read_text(encoding="utf-8")).requirements
            for requirement in requirements:
                if install.hashed:
                    hashed[(install.environment, requirement.key)] = (requirement.version, name)
                    continue
                earlier = hashed.get((install.environment, requirement.key))
                if not earlier or earlier[0] == requirement.version:
                    continue
                pair = Replacement(file, job, requirement.key, earlier[1], earlier[0], name, requirement.version)
                if pair in REPLACEMENTS:
                    if used is not None:
                        used.add(pair)
                    continue
                near = [entry for entry in REPLACEMENTS
                        if (entry.workflow, entry.job, entry.package) == (file, job, requirement.key)]
                note = (f" (REPLACEMENTS allows only {near[0].gap_file} {near[0].gap_version} over "
                        f"{near[0].hashed_file} {near[0].hashed_version}; see its comment for why)") if near else ""
                findings.append(Finding(
                    file, install.line,
                    f"job {job!r} installs {requirement.name}=={requirement.version} from {name} after "
                    f"{earlier[1]} installed {earlier[0]} with its hash, so the unhashed version replaces it{note}",
                    f"pin the same version in both files, or install {earlier[1]} after {name}"))
    return findings


def check_workflow(path: Path, root: Path = ROOT, used: set | None = None) -> list[Finding]:
    text = path.read_text(encoding="utf-8")
    file = path.relative_to(root).as_posix() if path.is_relative_to(root) else path.name
    source_lines = text.splitlines()
    uses, scripts = workflow_parts(text)
    findings = []
    for item in uses:
        findings.extend(check_uses(item, source_lines, file))
    installs: dict[str, list[PipInstall]] = {}
    for script in scripts:
        findings.extend(check_script(script, source_lines, file, root, installs.setdefault(script.job, [])))
    for job, job_installs in installs.items():
        findings.extend(check_versions(job_installs, file, job, root, used))
    # A step shared through a YAML alias is visited once per job that uses it.
    return sorted(set(findings), key=lambda finding: (finding.file, finding.line, finding.reason))


def workflow_files(root: Path = ROOT) -> list[Path]:
    directory = root / ".github" / "workflows"
    return sorted([*directory.glob("*.yml"), *directory.glob("*.yaml")])


def check(root: Path = ROOT) -> list[Finding]:
    used: set = set()
    findings = [finding for path in workflow_files(root) for finding in check_workflow(path, root, used)]
    for stale in sorted(REPLACEMENTS - used, key=str):
        findings.append(Finding("rust/ci/workflow_pins.py", 1,
                                f"REPLACEMENTS allows {stale.gap_file} {stale.package} {stale.gap_version} over "
                                f"{stale.hashed_file} {stale.hashed_version} in {stale.workflow} job {stale.job!r}, "
                                "which no install needs any more",
                                "remove that entry from REPLACEMENTS"))
    return findings


def hashed_files(root: Path = ROOT) -> list[Path]:
    """Every rust/ci requirement file that carries a hash."""
    return sorted(path for path in (root / "rust" / "ci").glob("requirements-*.txt")
                  if any(requirement.hashes for requirement in
                         parse_requirements(path.read_text(encoding="utf-8")).requirements))


# --- Upstream (network; only report and write call these) -------------------

def _get(url: str, accept: str = "application/json") -> bytes:
    headers = {"Accept": accept, "User-Agent": "workflow-pins"}
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token and urllib.parse.urlsplit(url).hostname == "api.github.com":
        headers["Authorization"] = f"Bearer {token}"
    with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=30) as response:
        return response.read()


class Upstream:
    """What the network says now. Tests pass a fake."""

    def resolve(self, repository: str, ref: str) -> str:
        """The commit ``ref`` names in ``repository`` (an annotated tag is
        dereferenced to its commit)."""
        quoted = urllib.parse.quote(ref, safe="")
        sha = _get(f"https://api.github.com/repos/{repository}/commits/{quoted}",
                   "application/vnd.github.sha").decode("ascii").strip()
        if not SHA.fullmatch(sha):
            raise RuntimeError(f"{repository}@{ref} did not resolve to a commit sha")
        return sha

    def hashes(self, name: str, version: str) -> list[str]:
        """The sha256 of every file PyPI serves for ``name==version``."""
        data = json.loads(_get(f"https://pypi.org/pypi/{urllib.parse.quote(name)}/{urllib.parse.quote(version)}/json"))
        digests = sorted({entry["digests"]["sha256"] for entry in data["urls"] if not entry.get("yanked")})
        if not digests:
            raise RuntimeError(f"PyPI lists no files for {name}=={version}")
        return digests

    def latest(self, name: str) -> str:
        return json.loads(_get(f"https://pypi.org/pypi/{urllib.parse.quote(name)}/json"))["info"]["version"]


@dataclass
class ActionPin:
    file: str
    line: int
    action: str
    sha: str
    ref: str

    @property
    def repository(self) -> str:
        return "/".join(self.action.split("/")[:2])


def action_pins(root: Path = ROOT) -> list[ActionPin]:
    pins = []
    for path in workflow_files(root):
        text = path.read_text(encoding="utf-8")
        lines = text.splitlines()
        for item in workflow_parts(text)[0]:
            match = ACTION.fullmatch(item.value.strip())
            tail = COMMENT.fullmatch(lines[item.node.end_mark.line][item.node.end_mark.column:])
            if match and SHA.fullmatch(match["ref"]) and tail:
                pins.append(ActionPin(path.relative_to(root).as_posix(), item.node.start_mark.line + 1,
                                      match["action"], match["ref"], tail["ref"]))
    return pins


def report(upstream: Upstream, root: Path = ROOT, out=sys.stdout) -> int:
    """Print every pin beside what upstream says now; 1 when any differs."""
    moved = 0
    seen = {}
    for pin in action_pins(root):
        key = (pin.repository, pin.ref)
        if key not in seen:
            seen[key] = upstream.resolve(pin.repository, pin.ref)
        now = seen[key]
        state = "same" if now == pin.sha else f"MOVED to {now}"
        moved += now != pin.sha
        print(f"action  {pin.file}:{pin.line}  {pin.action}  {pin.ref}  {pin.sha}  {state}", file=out)
    for path in hashed_files(root):
        file = path.relative_to(root).as_posix()
        for requirement in parse_requirements(path.read_text(encoding="utf-8")).requirements:
            files = upstream.hashes(requirement.name, requirement.version)
            latest = upstream.latest(requirement.name)
            hashes = "hashes same" if sorted(requirement.hashes) == files else "HASHES DIFFER from PyPI"
            newer = "" if latest == requirement.version else f"; PyPI's newest is {latest}"
            moved += hashes != "hashes same"
            print(f"package {file}:{requirement.line}  {requirement.name}=={requirement.version}  {hashes}{newer}",
                  file=out)
    return 1 if moved else 0


def write_actions(upstream: Upstream, targets: dict[str, str], refresh: bool, root: Path = ROOT,
                  out=sys.stdout) -> int:
    """Rewrite ``uses:`` pins: each action in ``targets`` (action or repo ->
    new ref), or with ``refresh`` every pin to what its comment resolves to."""
    changed = 0
    resolved = {}
    for path in workflow_files(root):
        text = path.read_bytes().decode("utf-8")
        lines = text.splitlines(keepends=True)
        edits = []
        for item in workflow_parts(text)[0]:
            match = ACTION.fullmatch(item.value.strip())
            if not match:
                continue
            action, repository = match["action"], "/".join(match["action"].split("/")[:2])
            tail = COMMENT.fullmatch(lines[item.node.end_mark.line][item.node.end_mark.column:].rstrip("\r\n"))
            old_ref = tail["ref"] if tail and SHA.fullmatch(match["ref"]) else match["ref"]
            if action in targets or repository in targets:
                ref = targets.get(action, targets.get(repository))
            elif refresh:
                ref = old_ref
            else:
                continue
            key = (repository, ref)
            if key not in resolved:
                resolved[key] = upstream.resolve(repository, ref)
            new = f"{action}@{resolved[key]} # {ref}"
            line = item.node.start_mark.line
            if item.node.end_mark.line != line:
                raise RuntimeError(f"{path.name}:{line + 1}: a uses value that spans lines cannot be rewritten")
            old = lines[line]
            ending = old[len(old.rstrip("\r\n")):]
            replaced = old[:item.node.start_mark.column] + new + ending
            if replaced != old:
                edits.append((line, replaced))
                print(f"{path.relative_to(root).as_posix()}:{line + 1}: {item.value.strip()} -> {new}", file=out)
        for line, replaced in edits:
            lines[line] = replaced
        if edits:
            path.write_bytes("".join(lines).encode("utf-8"))
            changed += len(edits)
    return changed


def write_requirements(upstream: Upstream, versions: dict[str, str], files: list[Path], root: Path = ROOT,
                       out=sys.stdout) -> int:
    """Set ``versions`` (canonical name -> version) with fresh hashes in every
    hashed file that pins them, and rehash every requirement of ``files``."""
    changed = 0
    targets = {path.resolve() for path in files}
    for path in sorted(set(hashed_files(root)) | {path for path in files}):
        text = path.read_bytes().decode("utf-8")
        rehash = path.resolve() in targets

        def replace(requirement: Requirement):
            version = versions.get(requirement.key, requirement.version)
            if requirement.key not in versions and not rehash:
                return None
            hashes = upstream.hashes(requirement.name, version)
            if version == requirement.version and hashes == requirement.hashes:
                return None
            print(f"{path.relative_to(root).as_posix()}:{requirement.line}: {requirement.name}=={requirement.version}"
                  f" -> {version} ({len(hashes)} hashes)", file=out)
            return Requirement(requirement.name, requirement.extras, version, requirement.marker, hashes,
                               requirement.line, requirement.start, requirement.end)

        new = rewrite_requirements(text, replace)
        if new != text:
            path.write_bytes(new.encode("utf-8"))
            changed += 1
    return changed


def main(argv=None, upstream: Upstream | None = None, root: Path = ROOT) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check", help="the guard's findings for this checkout (offline)")
    commands.add_parser("report", help="every pin beside what upstream resolves to now (network)")
    write = commands.add_parser("write", help="rewrite pins (network); never commits")
    write.add_argument("--action", action="append", default=[], metavar="OWNER/REPO[/PATH]@REF")
    write.add_argument("--refresh-actions", action="store_true")
    write.add_argument("--requirement", action="append", default=[], metavar="NAME==VERSION")
    write.add_argument("--hash-file", action="append", default=[], type=Path, metavar="FILE")
    args = parser.parse_args(argv)
    if args.command == "check":
        findings = check(root)
        for finding in findings:
            print(finding)
        print(f"{len(findings)} finding(s)")
        return 1 if findings else 0
    upstream = upstream or Upstream()
    if args.command == "report":
        return report(upstream, root)
    targets = {}
    for value in args.action:
        if not ACTION.fullmatch(value):
            parser.error(f"--action {value!r} is not owner/repo[/path]@ref")
        name, ref = value.rsplit("@", 1)
        targets[name] = ref
    versions = {}
    for value in args.requirement:
        name, separator, version = value.partition("==")
        if not separator or not name or not version:
            parser.error(f"--requirement {value!r} is not name==version")
        versions[canonical(name)] = version
    files = [path if path.is_absolute() else root / path for path in args.hash_file]
    if not (targets or args.refresh_actions or versions or files):
        parser.error("write needs --action, --refresh-actions, --requirement or --hash-file")
    changed = 0
    if targets or args.refresh_actions:
        changed += write_actions(upstream, targets, args.refresh_actions, root)
    if versions or files:
        changed += write_requirements(upstream, versions, files, root)
    print(f"{changed} change(s) written; nothing was committed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
