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
closures are complete, which the hash-checked install itself refuses. A
``${{ }}`` expression is read as one word: Actions substitutes its value into
the script before the shell runs, so what a matrix value, an input or a job
output expands to is outside what this guard reads (one used as a command
with arguments is refused). Code in another language inside a script
(``python -c``, a Python here-document) is refused only when it names an
install or download. OS package managers (apt, brew, choco) and the
``cargo`` and ``go`` builds' own resolution are outside it too.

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
import posixpath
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
        option = re.search(r"(?:^|\s)(--?[A-Za-z][\w-]*)", rest)
        if option or "--" in rest:
            name = option.group(1) if option else "--"
            parsed.errors.append((start + 1, f"option {name!r} is not a pinned requirement"))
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
# .NET and PowerShell spellings that download without a downloader command.
DOWNLOAD_WORDS = re.compile(r"(?i)net\.webclient|\.download(?:file|string|data)|httpclient")
LOOPBACK = re.compile(r"(?i)^(?:https?://)?(?:127\.\d+\.\d+\.\d+|localhost|\[::1\])(?::\d+)?(?:/.*)?$")
# Words that open a compound command or a block; they hide nothing.
SHELL_KEYWORDS = {"if", "then", "else", "elif", "fi", "do", "done", "while", "until", "!", "foreach", "for",
                  "elseif", "try", "catch", "finally", "{", "}"}
# Commands that run another command named in their arguments.
WRAPPERS = {"sudo", "doas", "env", "time", "exec", "command", "builtin", "nice", "nohup", "timeout", "xargs",
            "stdbuf", "ionice", "setsid", "chronic", "unbuffer", "watch", "runuser", "su", "strace",
            "start-process", "parallel"}
POSIX_SHELLS = {"bash", "sh", "zsh", "dash", "ksh"}
POWERSHELLS = {"pwsh", "powershell"}
INTERPRETER = re.compile(r"python(\d+(\.\d+)*)?|py")
PIP_WORD = re.compile(r"pip(\d+(\.\d+)*)?")
PIP_GLOBAL_FLAGS = {"--disable-pip-version-check", "-q", "-qq", "-qqq", "--quiet", "-v", "--verbose",
                    "--no-cache-dir", "--no-input", "--no-color"}
PIP_READ_ONLY = {"list", "show", "freeze", "check", "help", "inspect", "debug"}
# pip settings an environment variable may carry: none of them chooses what
# is installed or where from.
PIP_ENVIRONMENT_ALLOWED = {"DISABLE_PIP_VERSION_CHECK", "NO_INPUT", "NO_COLOR", "PROGRESS_BAR", "ROOT_USER_ACTION",
                           "NO_CACHE_DIR"}
PIP_ENVIRONMENT = re.compile(r"(?<![A-Za-z0-9])PIP_(?P<name>[A-Z0-9_]+)")
# Commands that run or install a package by a name its registry can move.
MOVING = {"npx", "pnpx", "bunx", "pipx", "uvx", "pipenv", "poetry", "pdm", "conda", "mamba", "micromamba"}
# Text that installs or downloads, for a step this guard cannot split into
# commands (a `shell: python` step, inline code after `python -c`).
UNREADABLE = re.compile(
    r"(?i)(?<![\w.-])pip\d*(?:\.\d+)*(?![\w-])|-m\s*pip\b|(?<![\w.-])(?:curl|wget|npx|pipx|uvx|npm|yarn|pnpm)(?![\w-])"
    r"|\bcargo\s+install\b|\bgo\s+(?:install|get)\b|\bgit\s+(?:clone|fetch|pull)\b|urlretrieve|urlopen|urllib"
    r"|http\.client|\brequests\.|\bhttpx\b|invoke-webrequest|webclient|PIP_[A-Z]|pip\.(?:conf|ini)")
EXPRESSION = re.compile(r"\$\{\{.*?\}\}", re.S)
EXPRESSION_MARK = "\x01"


def _mapping(node) -> dict:
    if not isinstance(node, yaml.MappingNode):
        return {}
    return {key.value: value for key, value in node.value if isinstance(key, yaml.ScalarNode)}


def _scalar(node) -> str | None:
    return node.value if isinstance(node, yaml.ScalarNode) else None


def _working_directory(node) -> str | None:
    return _scalar(_mapping(_mapping(_mapping(node).get("defaults")).get("run")).get("working-directory"))


def _text(node) -> str:
    """A node's scalars joined, for reading which OS a `runs-on` names."""
    if isinstance(node, yaml.ScalarNode):
        return node.value
    if isinstance(node, yaml.SequenceNode):
        return " ".join(_text(item) for item in node.value)
    if isinstance(node, yaml.MappingNode):
        return " ".join(_text(value) for _, value in node.value)
    return ""


@dataclass
class Script:
    text: str
    node: yaml.ScalarNode
    shell: str | None
    directory: str
    job: str = ""
    step: str = ""
    runs_on: str = ""


@dataclass
class Uses:
    value: str
    node: yaml.ScalarNode


def _environment_keys(*nodes) -> list[yaml.ScalarNode]:
    return [key for node in nodes if isinstance(node, yaml.MappingNode)
            for key, _ in node.value if isinstance(key, yaml.ScalarNode)]


def _steps(steps_node, job_id: str, shell: str | None, directory: str, runs_on: str, uses: list, scripts: list,
           environment: list):
    for index, step_node in enumerate(steps_node.value if isinstance(steps_node, yaml.SequenceNode) else [], 1):
        step = _mapping(step_node)
        environment.extend(_environment_keys(step.get("env")))
        if isinstance(step.get("uses"), yaml.ScalarNode):
            uses.append(Uses(step["uses"].value, step["uses"]))
        if isinstance(step.get("run"), yaml.ScalarNode):
            name = _scalar(step.get("name")) or _scalar(step.get("id")) or f"step {index}"
            scripts.append(Script(step["run"].value, step["run"], _scalar(step.get("shell")) or shell,
                                  _scalar(step.get("working-directory")) or directory, job_id, name, runs_on))


def workflow_parts(text: str, environment: list | None = None):
    """Every ``uses:`` and ``run:`` of a workflow, from its parsed nodes, in
    job and step order; ``environment`` collects every ``env:`` key."""
    environment = [] if environment is None else environment
    root = yaml.compose(text, Loader=yaml.SafeLoader)
    workflow = _mapping(root)
    environment.extend(_environment_keys(workflow.get("env")))
    top_directory = _working_directory(root) or "."
    top_shell = _scalar(_mapping(_mapping(workflow.get("defaults")).get("run")).get("shell"))
    uses, scripts = [], []
    for job_id, job_node in _mapping(workflow.get("jobs")).items():
        job = _mapping(job_node)
        environment.extend(_environment_keys(job.get("env")))
        if isinstance(job.get("uses"), yaml.ScalarNode):
            uses.append(Uses(job["uses"].value, job["uses"]))
        job_directory = _working_directory(job_node) or top_directory
        job_shell = _scalar(_mapping(_mapping(job.get("defaults")).get("run")).get("shell")) or top_shell
        _steps(job.get("steps"), job_id, job_shell, job_directory, _text(job.get("runs-on")), uses, scripts,
               environment)
    return uses, scripts


def action_parts(text: str, environment: list):
    """The ``uses:`` and ``run:`` of a local composite action's steps, and
    what it runs (``runs.using``)."""
    root = yaml.compose(text, Loader=yaml.SafeLoader)
    runs = _mapping(_mapping(root).get("runs"))
    uses, scripts = [], []
    _steps(runs.get("steps"), "(composite action)", None, ".", "", uses, scripts, environment)
    if isinstance(runs.get("image"), yaml.ScalarNode):
        uses.append(Uses(runs["image"].value, runs["image"]))
    return _scalar(runs.get("using")) or "", uses, scripts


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
        return []  # read by check_local_action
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
    """The 1-based file line of a script's line ``index`` (0-based)."""
    start = script.node.start_mark.line
    if script.node.style == "|":
        return start + 2 + index
    end = script.node.end_mark.line
    for number in range(start, min(end + 1, len(source_lines))):
        if needle and needle in source_lines[number]:
            return number + 1
    return start + 1


# --- Reading a run: script ---------------------------------------------------
#
# A small scanner per shell dialect splits a script into commands the way the
# shell would: quotes (multi-line ones included), escapes and line
# continuations, comments only at the start of a word, here-documents and
# here-strings, redirections (dropped with their targets), and the commands
# inside $(...), backticks (bash) and @(...) (PowerShell), which run too. A
# ${{ }} expression is one word whose value the guard cannot know.

class ScanError(ValueError):
    pass


@dataclass
class Word:
    text: str
    dynamic: bool = False  # holds a $variable, a substitution or a ${{ }} expression


@dataclass
class Command:
    words: list
    line: int  # 0-based line of the script it starts on
    heredoc: str | None = None
    redirects: list = field(default_factory=list)
    heredoc_literal: bool = True  # its delimiter was quoted, so nothing in it expands


class _Scanner:
    def __init__(self, text: str, dialect: str, line: int = 0):
        self.s, self.dialect, self.i, self.line = EXPRESSION.sub(EXPRESSION_MARK, text), dialect, 0, line
        self.commands: list[Command] = []
        self.words: list[Word] = []
        self.buffer: list[str] = []
        self.active = self.dynamic = self.redirect_next = False
        self.command_line = line
        self.redirects: list[str] = []
        self.heredocs: list[tuple[str, bool]] = []

    # words and commands
    def add(self, text: str, dynamic: bool = False):
        if not self.active and not self.words:
            self.command_line = self.line
        self.buffer.append(text)
        self.active = True
        self.dynamic = self.dynamic or dynamic

    def end_word(self):
        if self.active:
            word = Word("".join(self.buffer), self.dynamic)
            if self.redirect_next:
                self.redirects.append(word.text)
                self.redirect_next = False
            else:
                self.words.append(word)
        self.buffer, self.active, self.dynamic = [], False, False

    def end_command(self):
        self.end_word()
        if self.redirect_next:
            raise ScanError("a redirection names no target")
        if self.words or self.redirects:
            self.commands.append(Command(self.words, self.command_line, None, self.redirects))
        self.words, self.redirects = [], []

    def substitute(self, body: str, dialect: str | None = None):
        inner = _Scanner(body, dialect or self.dialect, self.line)
        inner.run()
        self.commands.extend(inner.commands)
        self.line += body.count("\n")

    def close(self, start: int, opening: str = "(", closing: str = ")") -> int:
        """The index of the bracket closing the one at ``start``, skipping
        quoted text."""
        depth, i, s = 0, start, self.s
        escape = "\\" if self.dialect == "bash" else "`"
        while i < len(s):
            c = s[i]
            if c == escape:
                i += 2
                continue
            if c == "'":
                end = s.find("'", i + 1)
                if end < 0:
                    break
                i = end + 1
                continue
            if c == '"':
                i += 1
                while i < len(s) and s[i] != '"':
                    i += 2 if s[i] == escape else 1
                i += 1
                continue
            if c == opening:
                depth += 1
            elif c == closing:
                depth -= 1
                if depth == 0:
                    return i
            i += 1
        raise ScanError(f"an unclosed {opening}")

    def skip_comment(self):
        end = self.s.find("\n", self.i)
        self.i = len(self.s) if end < 0 else end

    def run(self):
        (self.run_bash if self.dialect == "bash" else self.run_pwsh)()
        self.end_command()
        if self.heredocs:
            raise ScanError("a here-document has no body")
        return self

    # bash
    def run_bash(self):
        s = self.s
        while self.i < len(s):
            c = s[self.i]
            if c == "\\":
                if s.startswith("\\\n", self.i):
                    self.line += 1
                else:
                    self.add(s[self.i + 1:self.i + 2])
                self.i += 2
            elif c == "'":
                end = s.find("'", self.i + 1)
                if end < 0:
                    raise ScanError("an unclosed single quote")
                self.add(s[self.i + 1:end])
                self.line += s.count("\n", self.i, end)
                self.i = end + 1
            elif c == '"':
                self.bash_double_quote()
            elif c == "`":
                self.bash_backtick()
            elif c == "$":
                self.dollar()
            elif c == EXPRESSION_MARK:
                self.add("${{ }}", True)
                self.i += 1
            elif c == "#" and not self.active:
                self.skip_comment()
            elif c in " \t\r":
                self.end_word()
                self.i += 1
            elif c == "\n":
                self.end_command()
                self.line += 1
                self.i += 1
                self.read_heredocs()
            elif c == "&" and s.startswith("&>", self.i):
                self.end_word()
                self.i += 3 if s.startswith("&>>", self.i) else 2
                self.redirect_next = True
            elif c in ";&|()":
                self.end_command()
                self.i += 2 if s[self.i:self.i + 2] in ("&&", "||", ";;", "|&") else 1
            elif c in "<>":
                self.redirect()
            else:
                self.add(c)
                self.i += 1

    def bash_double_quote(self):
        s = self.s
        self.i += 1
        self.add("")
        while self.i < len(s):
            c = s[self.i]
            if c == '"':
                self.i += 1
                return
            if c == "\\" and s[self.i + 1:self.i + 2] in ('$', '`', '"', '\\', '\n'):
                if s[self.i + 1] == "\n":
                    self.line += 1
                else:
                    self.add(s[self.i + 1])
                self.i += 2
            elif c == "`":
                self.bash_backtick()
            elif c == "$":
                self.dollar()
            elif c == EXPRESSION_MARK:
                self.add("${{ }}", True)
                self.i += 1
            else:
                self.line += c == "\n"
                self.add(c)
                self.i += 1
        raise ScanError("an unclosed double quote")

    def bash_backtick(self):
        s, j = self.s, self.i + 1
        while j < len(s) and s[j] != "`":
            j += 2 if s[j] == "\\" else 1
        if j >= len(s):
            raise ScanError("an unclosed backtick")
        self.add("`...`", True)
        self.substitute(s[self.i + 1:j].replace("\\`", "`"))
        self.i = j + 1

    def dollar(self):
        s = self.s
        if s.startswith("$((", self.i):
            end = self.close(self.i + 1)
            self.add(s[self.i:end + 1], True)
            self.line += s.count("\n", self.i, end)
            self.i = end + 1
        elif s.startswith("$(", self.i):
            end = self.close(self.i + 1)
            self.add("$(...)", True)
            self.substitute(s[self.i + 2:end])
            self.i = end + 1
        elif s.startswith("${", self.i):
            end = self.close(self.i + 1, "{", "}")
            self.add(s[self.i:end + 1], True)
            self.i = end + 1
        else:
            pattern = r"\$(?:[A-Za-z_][A-Za-z0-9_]*(?::[A-Za-z_][A-Za-z0-9_]*)?|[0-9?@*#$!_-])" \
                if self.dialect == "pwsh" else r"\$(?:[A-Za-z_][A-Za-z0-9_]*|[0-9?@*#$!-])"
            match = re.compile(pattern).match(s, self.i)
            if match:
                self.add(match.group(0), True)
                self.i = match.end()
            else:
                self.add("$")
                self.i += 1

    def redirect(self):
        """A redirection: dropped, with the file it names."""
        s = self.s
        prefix = "".join(self.buffer)
        if self.active and not self.dynamic and (prefix.isdigit() or prefix == "*"):
            self.buffer, self.active = [], False  # a file descriptor prefix (2>, *>)
        self.end_word()
        if s[self.i] in "<>" and s.startswith("(", self.i + 1) and self.dialect == "bash":
            end = self.close(self.i + 1)  # process substitution <(...) or >(...)
            self.add("<(...)", True)
            self.substitute(s[self.i + 2:end])
            self.i = end + 1
            return
        for operator in ("<<<", "<<-", "<<", "<>", "<&", ">>", ">|", ">&", "<", ">"):
            if s.startswith(operator, self.i):
                break
        self.i += len(operator)
        if operator in (">&", "<&"):
            match = re.compile(r"\d+-?|-").match(s, self.i)
            if match:
                self.i = match.end()
                return
        if operator in ("<<", "<<-") and self.dialect == "bash":
            while s[self.i:self.i + 1] in (" ", "\t"):
                self.i += 1
            match = re.compile(r"""(['"]?)([^\s'";&|<>()]+)\1""").match(s, self.i)
            if not match:
                raise ScanError("a here-document names no delimiter")
            self.heredocs.append((match.group(2), operator == "<<-", bool(match.group(1))))
            self.i = match.end()
            return
        self.redirect_next = True

    def read_heredocs(self):
        for delimiter, strip, quoted in self.heredocs:
            body = []
            while True:
                if self.i >= len(self.s):
                    raise ScanError(f"the here-document {delimiter} never ends")
                end = self.s.find("\n", self.i)
                end = len(self.s) if end < 0 else end
                line = self.s[self.i:end]
                self.i, self.line = end + 1, self.line + 1
                if (line.lstrip("\t") if strip else line).rstrip("\r") == delimiter:
                    break
                body.append(line)
            if self.commands:
                self.commands[-1].heredoc = "\n".join(body)
                self.commands[-1].heredoc_literal = quoted
        self.heredocs = []

    # PowerShell
    def run_pwsh(self):
        s = self.s
        while self.i < len(s):
            c = s[self.i]
            if c == "`":
                rest = s[self.i + 1:self.i + 3]
                if rest.startswith("\n") or rest == "\r\n":
                    self.i += 1 + (2 if rest == "\r\n" else 1)
                    self.line += 1
                else:
                    self.add(s[self.i + 1:self.i + 2])
                    self.i += 2
            elif c == "'":
                self.pwsh_single_quote()
            elif c == '"':
                self.pwsh_double_quote()
            elif c == "@" and re.compile(r"""@(['"])[ \t]*\r?\n""").match(s, self.i):
                self.here_string()
            elif c == "@" and s.startswith("@(", self.i):
                end = self.close(self.i + 1)
                self.add("@(...)", True)
                self.substitute(s[self.i + 2:end])
                self.i = end + 1
            elif c == "$":
                self.dollar()
            elif c == EXPRESSION_MARK:
                self.add("${{ }}", True)
                self.i += 1
            elif s.startswith("<#", self.i):
                end = s.find("#>", self.i)
                if end < 0:
                    raise ScanError("an unclosed <# comment")
                self.line += s.count("\n", self.i, end)
                self.i = end + 2
            elif c == "#" and not self.active:
                self.skip_comment()
            elif c in " \t\r":
                self.end_word()
                self.i += 1
            elif c == "\n":
                self.end_command()
                self.line += 1
                self.i += 1
            elif c == "&" and not s.startswith("&&", self.i) and not self.active and not self.words:
                self.i += 1  # the call operator
            elif c in ";|(){}&":
                self.end_command()
                self.i += 2 if s[self.i:self.i + 2] in ("&&", "||") else 1
            elif c in "<>":
                self.redirect()
            else:
                self.add(c)
                self.i += 1

    def pwsh_single_quote(self):
        s, j, text = self.s, self.i + 1, []
        while True:
            end = s.find("'", j)
            if end < 0:
                raise ScanError("an unclosed single quote")
            text.append(s[j:end])
            if s.startswith("''", end):
                text.append("'")
                j = end + 2
                continue
            break
        self.add("".join(text))
        self.line += s.count("\n", self.i, end)
        self.i = end + 1

    def pwsh_double_quote(self):
        s = self.s
        self.i += 1
        self.add("")
        while self.i < len(s):
            c = s[self.i]
            if c == '"':
                if s.startswith('""', self.i):
                    self.add('"')
                    self.i += 2
                    continue
                self.i += 1
                return
            if c == "`":
                self.add(s[self.i + 1:self.i + 2])
                self.i += 2
            elif c == "$":
                self.dollar()
            elif c == EXPRESSION_MARK:
                self.add("${{ }}", True)
                self.i += 1
            else:
                self.line += c == "\n"
                self.add(c)
                self.i += 1
        raise ScanError("an unclosed double quote")

    def here_string(self):
        s = self.s
        quote = s[self.i + 1]
        start = s.find("\n", self.i) + 1
        match = re.compile(rf"^[ \t]*{quote}@", re.M).search(s, start)
        if not match:
            raise ScanError("an unclosed here-string")
        body = s[start:match.start()]
        self.add(body, quote == '"')
        if quote == '"':
            position = 0
            while (begin := body.find("$(", position)) >= 0:
                inner = _Scanner(body, "pwsh")
                end = inner.close(begin + 1)
                self.substitute(body[begin + 2:end])
                position = end + 1
        self.line += s.count("\n", self.i, match.end())
        self.i = match.end()


def scan(text: str, dialect: str) -> list[Command]:
    """The commands of a script, in order, as ``dialect`` (bash or pwsh)
    splits them; ScanError when it cannot."""
    return _Scanner(text, dialect).run().commands


def _basename(text: str) -> str:
    return re.sub(r"\.exe$", "", PurePosixPath(text.replace("\\", "/")).name.lower())


def _strip(words: list[Word]) -> tuple[list[str], list[Word]]:
    """(leading NAME=value assignments, the command's own words)."""
    assignments, index = [], 0
    while index < len(words):
        text = words[index].text
        if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", text, re.S):
            assignments.append(text)
        elif words[index].dynamic and index + 1 < len(words) and words[index + 1].text in ("=", "+="):
            assignments.append(text)  # PowerShell's $name = <command>
            index += 1
        elif text.lower() not in SHELL_KEYWORDS or words[index].dynamic:
            break
        index += 1
    return assignments, words[index:]


def _mentions_pip(words: list[Word]) -> bool:
    for index, word in enumerate(words):
        text = word.text
        if PIP_WORD.fullmatch(_basename(text)) or re.fullmatch(r"pip(\d+(\.\d+)*)?\.(?:__main__|_internal\S*)", text):
            return True
        following = words[index + 1].text if index + 1 < len(words) else ""
        if re.fullmatch(r"-[A-Za-z]*m", text) and re.match(r"pip(?!x)", following):
            return True
        if re.fullmatch(r"-[A-Za-z]*mpip(?!x)\S*", text):
            return True
    return False


def _pip_call(words: list[Word]) -> tuple[str, list[Word]] | None:
    """(environment, pip's arguments) when these words run pip in a form this
    guard reads: ``pip``, ``pip3[.N]``, or a Python (``python[3[.N]]``,
    ``py [-3[.N]]``, a ``$variable``) with known options and ``-m pip``."""
    first, name = words[0], _basename(words[0].text)
    if not first.dynamic and PIP_WORD.fullmatch(name):
        return "python", words[1:]
    variable = first.dynamic and re.fullmatch(r"\$\{?[A-Za-z_][A-Za-z0-9_:]*\}?", first.text)
    if not variable and (first.dynamic or not INTERPRETER.fullmatch(name)):
        return None
    environment = first.text if variable else "python"
    index = 1
    while index < len(words):
        text = words[index].text
        if text in ("-X", "-W"):
            index += 2
            continue
        if name == "py" and re.fullmatch(r"-\d+(\.\d+)?(-(32|64))?", text):
            index += 1
            continue
        match = re.fullmatch(r"-([bBdEiIOqsSuv]*)(m)?(.*)", text, re.S) if re.match(r"-[^-]", text) else None
        if not match or (match[3] and not match[2]):
            return None
        if match[2]:
            module = match[3] or (words[index + 1].text if index + 1 < len(words) else "")
            rest = index + (1 if match[3] else 2)
            return (environment, words[rest:]) if module == "pip" else None
        index += 1
    return None


def _requirement_path(file: str, directory: str, moved: bool) -> tuple[str, str] | str:
    clean = file.replace("\\", "/")
    if clean.startswith(("/", "~")) or re.match(r"[A-Za-z]:", clean):
        return (f"requirement file {file} is outside the checkout", "name a file under rust/ci by its path")
    if moved:
        return (f"-r {file} follows a directory change this guard does not follow",
                "install before changing directory, or set the step's working-directory")
    if "${{" in directory or "$" in directory:
        return (f"the step's working-directory {directory!r} is an expression, so -r {file} cannot be found",
                "give the step a literal working-directory")
    normal = posixpath.normpath(posixpath.join(directory or ".", clean))
    if normal == ".." or normal.startswith("../"):
        return (f"requirement file {file} is outside the checkout", "name a file under rust/ci by its path")
    return normal


def check_pip(arguments: list[Word], directory: str, root: Path,
              moved: bool = False) -> tuple[str, str] | list[str] | None:
    """(reason, fix) when this pip call is not pinned; the installed files
    when it installs pinned files; None when it installs nothing."""
    words = list(arguments)
    while words and words[0].text.startswith("-") and words[0].text not in ("--version", "-V"):
        option = words.pop(0)
        if option.dynamic or option.text not in PIP_GLOBAL_FLAGS:
            return (f"pip option {option.text!r} before the command is not one this guard reads",
                    "drop it, or teach rust/ci/workflow_pins.py why it is safe")
    if not words:
        return None
    command = words[0]
    if command.dynamic:
        return (f"pip runs the command {command.text!r}, which this guard cannot read",
                "write the pip command literally")
    if command.text in ("--version", "-V") or command.text in PIP_READ_ONLY:
        return None
    if command.text != "install":
        return (f"`pip {command.text}` is not a pip command this guard reads",
                "install with `pip install --require-hashes -r <file>`, or use a read-only command "
                "(list, show, freeze, check)")
    files, require_hashes, only_binary, index = [], False, False, 1
    while index < len(words):
        word = words[index]
        text = word.text
        if word.dynamic:
            return (f"pip install {text!r} holds a $variable or ${{{{ }}}} expression this guard cannot read",
                    "write the requirement file and options literally")
        if text in ("-r", "--requirement"):
            if index + 1 >= len(words) or words[index + 1].dynamic:
                return (f"`{text}` names no literal file", "give each -r one requirement file")
            files.append(words[index + 1].text)
            index += 2
            continue
        if text.startswith("--requirement="):
            files.append(text.split("=", 1)[1])
        elif re.match(r"-r[^-]", text):
            files.append(text[2:])
        elif text == "--require-hashes":
            require_hashes = True
        elif text == "--only-binary=:all:" or (text == "--only-binary" and index + 1 < len(words)
                                               and words[index + 1].text == ":all:"):
            only_binary = True
            index += 2 if text == "--only-binary" else 1
            continue
        elif text in ("-U", "--upgrade", "--upgrade-strategy", "-e", "--editable", "-c", "--constraint") \
                or text.startswith(("--upgrade-strategy=", "--editable=", "--constraint=", "-e", "-c")):
            return (f"pip install {text} installs something no hash pins",
                    "install from a requirement file with --require-hashes; leave pip at the version "
                    "setup-python provides")
        elif text.startswith("-"):
            if text not in PIP_FLAGS:
                return (f"pip option {text!r} is not one this guard recognises",
                        "drop it, or teach rust/ci/workflow_pins.py why it is safe")
        else:
            return (f"pip install {text!r} names a package on the command line, where no hash can pin it",
                    "move it, with its whole dependency closure, into a requirement file with --hash lines "
                    "(`python rust/ci/workflow_pins.py write --hash-file <file>`) and install that with "
                    "--require-hashes")
        index += 1
    if not files:
        return ("pip install installs nothing from a requirement file",
                "install from a requirement file with --require-hashes")
    resolved = []
    for file in files:
        normal = _requirement_path(file, directory, moved)
        if isinstance(normal, tuple):
            return normal
        resolved.append(normal)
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
            if any(requirement.hashes for requirement in parsed.requirements):
                return (f"{file} carries hashes but ACCEPTED_GAP_FILES lists it as unhashed, and one hash puts "
                        "its whole pip command in hash mode",
                        "hash every requirement of its closure and remove it from ACCEPTED_GAP_FILES, or drop "
                        "the hashes")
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
    if not only_binary:
        return ("a hashed install without --only-binary=:all: may build a source archive, whose build "
                "backend pip fetches without a hash", "add --only-binary=:all: to this command")
    return resolved


def _fetch(command: str, arguments: list[Word]) -> str | None:
    """Why this command reads the network, or None when it does not (or
    only reads the GitHub API or a loopback service)."""
    texts = [word.text for word in arguments]
    first = texts[0].lower() if texts else ""
    if command in DOWNLOADERS:
        urls = [text for text in texts if "://" in text or LOOPBACK.match(text)]
        if urls and all(LOOPBACK.match(url) for url in urls):
            return None
        return f"`{command}` downloads from the network"
    if any(DOWNLOAD_WORDS.search(text) for text in [command, *texts]):
        return "a .NET web client downloads from the network"
    if command == "gh":
        if first == "api":
            fields = {"-f", "-F", "--field", "--raw-field", "--input"}
            methods = {texts[i + 1].upper() for i, word in enumerate(texts[:-1]) if word in ("-X", "--method")}
            if not fields & set(texts) and methods <= {"GET"} and not any(
                    re.match(r"--(?:field|raw-field|input|method)=", text) for text in texts):
                return None
            return "`gh api` with a method or fields writes through the API"
        return f"`gh {first}` reads from GitHub"
    if command == "git" and first in ("fetch", "pull", "ls-remote", "submodule", "remote"):
        return f"`git {first}` reads from a remote"
    if command == "docker" and first == "pull":
        return "`docker pull` fetches an image"
    return None


def _moving_installer(command: str, arguments: list[Word]) -> str | None:
    texts = [word.text for word in arguments]
    first = texts[0] if texts else ""
    if command in MOVING:
        return f"`{command}` runs or installs a package by a name its registry can move"
    if command == "npm" and first not in ("ci", "run", "run-script", "test", "t", "--version", "-v", "ls", "help"):
        return f"`npm {first}` is not `npm ci`, the install from package-lock.json this guard reads"
    if command in ("pnpm", "yarn", "bun") and not (
            first in ("run", "test", "--version")
            or (first == "install" and {"--frozen-lockfile", "--immutable"} & set(texts))):
        return f"`{command} {first}` may resolve packages outside the lock file"
    if command == "uv" and first not in ("--version", "version"):
        return f"`uv {first}` installs or runs packages this guard cannot check"
    if command == "cargo" and first in ("install", "binstall", "quickinstall"):
        return f"`cargo {first}` fetches a crate by name from the registry"
    if command == "go" and first in ("install", "get", "run"):
        return f"`go {first}` fetches a module by a name its owner can move"
    if command == "git" and first == "clone":
        return "`git clone` takes a branch its owner can move"
    return None


# Commands this guard reads; a wrapper's arguments are read again from the
# first of these.
KNOWN_COMMANDS = DOWNLOADERS | MOVING | POSIX_SHELLS | POWERSHELLS | {
    "npm", "pnpm", "yarn", "bun", "uv", "cargo", "go", "git", "gh", "docker", "eval", "trap", "cmd", "iex",
    "invoke-expression"}


def _wrapped(words: list[Word]) -> int | None:
    """Where the command a wrapper runs starts in its arguments."""
    for index, word in enumerate(words):
        name = _basename(word.text)
        if name in KNOWN_COMMANDS or PIP_WORD.fullmatch(name) or INTERPRETER.fullmatch(name) or word.dynamic:
            return index
    return None


@dataclass
class PipInstall:
    """One pinned pip install: its environment and files, in step order."""
    environment: str
    files: list[str]
    hashed: bool
    line: int


@dataclass
class _Read:
    """What one script's commands do, for check_script."""
    findings: list = field(default_factory=list)  # (line, reason, fix)
    installs: list = field(default_factory=list)  # (line, environment, files)
    fetches: list = field(default_factory=list)  # (index, line, command, arguments, why)
    commands: list = field(default_factory=list)  # every command with words, in order
    moved: bool = False


def _read_commands(text: str, dialect: str, directory: str, root: Path, read: _Read, offset: int = 0):
    try:
        commands = scan(text, dialect)
    except ScanError as error:
        if UNREADABLE.search(text) or any(re.search(rf"(?i)(?<![\w-]){re.escape(name)}(?![\w-])", text)
                                          for name in DOWNLOADERS):
            read.findings.append((offset, f"this script cannot be split into commands ({error}), so a pip call "
                                          "or download in it cannot be checked",
                                  "balance its quotes and brackets"))
        return
    for command in commands:
        _read_one(command, offset + command.line, directory, root, read)


def _read_one(command: Command, line: int, directory: str, root: Path, read: _Read):
    for text_value in [*(word.text for word in command.words), *command.redirects]:
        match = PIP_ENVIRONMENT.search(text_value)
        if (match and match["name"] not in PIP_ENVIRONMENT_ALLOWED) or re.search(r"(?i)pip\.(conf|ini)\b",
                                                                                   text_value):
            read.findings.append((line, f"`{text_value[:60]}` sets or names pip configuration, which can "
                                        "point an install at another index",
                                  "leave pip's configuration alone; pass options on the pip command line"))
            break
    assignments, words = _strip(command.words)
    if not words:
        return
    read.commands.append((line, words))
    first = words[0]
    name, arguments = _basename(first.text), words[1:]
    if "${{" in first.text and arguments:
        read.findings.append((line, f"`{first.text}` runs a ${{{{ }}}} expression as a command, so this guard "
                                    "cannot tell what runs", "name the command literally"))
        return
    if name in PRINTERS and not first.dynamic:
        return
    if name in ("cd", "pushd", "popd", "set-location", "sl", "push-location", "pop-location", "chdir"):
        read.moved = True
        return
    nested = _nested(name, arguments, command)
    if nested is not None:
        if isinstance(nested, tuple) and len(nested) == 2 and nested[0] in ("bash", "pwsh"):
            _read_commands(nested[1], nested[0], directory, root, read, line)
        elif nested:
            read.findings.append((line, nested, "run it as a step command of its own"))
        return
    if name in WRAPPERS and not first.dynamic:
        start = _wrapped(arguments)
        if start is not None:
            _read_one(Command(arguments[start:], command.line, command.heredoc), line, directory, root, read)
        return
    pip = _pip_call(words)
    if pip is not None:
        result = check_pip(pip[1], directory, root, read.moved)
        if isinstance(result, tuple):
            read.findings.append((line, *result))
        elif result:
            read.installs.append((line, pip[0], result))
        return
    moving = _moving_installer(name, arguments)
    if moving:
        read.findings.append((line, moving, "install from a lock file (npm ci, cargo --locked) or a download "
                                            "checked against a sha256 in the same script"))
        return
    if _mentions_pip(words):
        read.findings.append((line, f"`{' '.join(word.text for word in words)[:80]}` runs pip in a form this "
                                    "guard cannot read",
                              "call `python -m pip install --require-hashes -r <file>` (or pip/pip3) directly"))
        return
    if INTERPRETER.fullmatch(name) or first.dynamic:
        texts = [word.text for word in arguments]
        if "-c" in texts and texts.index("-c") + 1 < len(texts) and UNREADABLE.search(texts[texts.index("-c") + 1]):
            read.findings.append((line, "inline Python here installs or downloads, which this guard cannot read",
                                  "move it into a checked-in script, or install from hashed files"))
            return
        if "-m" in texts and texts.index("-m") + 1 < len(texts) and texts[texts.index("-m") + 1] in MOVING | {"uv"}:
            read.findings.append((line, f"`-m {texts[texts.index('-m') + 1]}` installs or runs packages by a "
                                        "moving name", "install from hashed requirement files"))
            return
        if first.dynamic and texts[:1] and texts[0] in ("install", "download", "add", "i", "get", "clone",
                                                        "fetch", "dlx", "x", "exec"):
            read.findings.append((line, f"`{first.text} {texts[0]}` runs a command named by a variable, so this "
                                        "guard cannot tell what it installs", "name the command literally"))
            return
    why = _fetch(name, arguments)
    if why:
        read.fetches.append((len(read.commands) - 1, line, name, arguments, why))


def _nested(name: str, arguments: list[Word], command: Command):
    """("bash"|"pwsh", script) for a command that runs a script given in its
    words or here-document; a reason when it runs one this guard cannot
    read; None when it is not such a command."""
    texts = [word.text for word in arguments]

    def literal(dialect: str, words: list[Word]):
        # A script built from a variable or a substitution is only known when
        # it runs, so it is refused, never guessed.
        if any(word.dynamic for word in words):
            return f"a {name} script here is built from a variable or substitution, which this guard cannot read"
        return (dialect, " ".join(word.text for word in words))

    def document(dialect: str):
        if command.heredoc is None:
            return None
        if not command.heredoc_literal and re.search(r"[$`]", command.heredoc):
            return (f"a here-document fed to {name} expands variables or substitutions, which this guard "
                    "cannot read; quote its delimiter (<<'EOF')")
        return (dialect, command.heredoc)

    if name in POSIX_SHELLS:
        for index, text in enumerate(texts):
            if re.fullmatch(r"-[A-Za-z]*c[A-Za-z]*", text):
                return literal("bash", arguments[index + 1:index + 2]) if index + 1 < len(texts) \
                    else "a shell -c with no script"
            if not text.startswith("-"):
                return None  # a script file: outside this guard
        return document("bash")
    if name in POWERSHELLS:
        for index, text in enumerate(texts):
            lower = text.lower()
            if lower.startswith("-e") and "-encodedcommand".startswith(lower.split(":")[0]) or lower in ("-ec", "-enc"):
                return "an encoded PowerShell command, which this guard cannot read"
            if lower.startswith("-c") and "-command".startswith(lower):
                return literal("pwsh", arguments[index + 1:])
            if lower.startswith("-f") and "-file".startswith(lower):
                return None
        return document("pwsh")
    if name == "cmd":
        joined = " ".join(texts)
        if UNREADABLE.search(joined) or any(_basename(text) in DOWNLOADERS for text in texts):
            return "a cmd /c command installs or downloads, which this guard cannot read"
        return None
    if name == "eval":
        return literal("bash", arguments)
    if name == "trap":
        return literal("bash", arguments[:1]) if texts else None
    if name in ("iex", "invoke-expression"):
        return literal("pwsh", arguments)
    if INTERPRETER.fullmatch(name) and command.heredoc is not None and UNREADABLE.search(command.heredoc):
        return "a Python here-document installs or downloads, which this guard cannot read"
    return None


def _dialects(script: Script) -> list[str] | None:
    """The dialects to read a script in, or None for a shell this guard does
    not split into commands. A default shell is bash on Linux and macOS and
    pwsh on Windows; a runner this guard cannot tell is read both ways."""
    if script.shell:
        shell = _basename(script.shell.split()[0])
        return ["bash"] if shell in POSIX_SHELLS else ["pwsh"] if shell in POWERSHELLS else None
    runs_on = script.runs_on.lower()
    windows, posix = "windows" in runs_on, bool(re.search(r"ubuntu|macos|linux", runs_on))
    if windows and not posix:
        return ["pwsh"]
    if posix and not windows:
        return ["bash"]
    return ["bash", "pwsh"]


def check_script(script: Script, source_lines: list[str], file: str, root: Path,
                 installs: list[PipInstall] | None = None) -> list[Finding]:
    dialects = _dialects(script)
    if dialects is None:
        findings = []
        for index, line in enumerate(script.text.splitlines()):
            if UNREADABLE.search(re.sub(r'[\^"]', "", line)):  # cmd's ^ escapes and quotes split no word
                findings.append(Finding(file, _physical_line(script, source_lines, index, line.strip()),
                                        f"a {script.shell} step mentions an install or download this guard "
                                        "cannot read", "do it in a bash or pwsh step"))
        return findings
    findings = []
    for number, dialect in enumerate(dialects):
        read = _Read()
        _read_commands(script.text, dialect, script.directory, root, read)
        for line, reason, fix in read.findings:
            findings.append(Finding(file, _physical_line(script, source_lines, line, ""), reason, fix))
        for index, line, command, arguments, why in read.fetches:
            where = _physical_line(script, source_lines, line, "")
            findings.extend(_check_fetch(script, file, where, command, arguments, why, read.commands, index))
        if installs is not None and number == 0:
            for line, environment, files in read.installs:
                installs.append(PipInstall(environment, files, not any(f in ACCEPTED_GAP_FILES for f in files),
                                           _physical_line(script, source_lines, line, "")))
    return sorted(set(findings), key=lambda finding: (finding.line, finding.reason))


def _output(arguments: list[Word]) -> str | None:
    texts = [word.text for word in arguments]
    for index, text in enumerate(texts[:-1]):
        if text.lower() in ("-outfile", "-o", "--output", "-destination"):
            return texts[index + 1]
    return None


def _checked(commands: list, start: int, output: str, digests: tuple[str, ...]) -> bool:
    """Whether the first command after ``start`` that names the downloaded
    file checks it against one of ``digests`` and stops on a mismatch:
    PowerShell's ``if ((Get-FileHash ... <file>).Hash -ne '<digest>') { throw ... }``
    or ``echo "<digest>  <file>" | sha256sum -c`` (bash -e stops on it)."""
    later = [words for _, words in commands[start + 1:]]
    for index, words in enumerate(later):
        texts = [word.text for word in words]
        if not any(output in text for text in texts):
            continue
        lower = [text.lower() for text in texts]
        if "get-filehash" in lower and output in texts and index + 2 < len(later):
            compare = [word.text.lower() for word in later[index + 1]]
            stop = [word.text.lower() for word in later[index + 2]]
            return "-ne" in compare and any(digest in compare for digest in digests) and stop[:1] == ["throw"]
        if _basename(texts[0]) in ("echo", "printf") and index + 1 < len(later):
            listed = any(re.fullmatch(rf"({'|'.join(digests)})  \*?{re.escape(output)}", text) for text in texts)
            check = [word.text for word in later[index + 1]]
            return listed and _basename(check[0]) in ("sha256sum", "shasum") and bool({"-c", "--check"} & set(check))
        return False
    return False


def _check_fetch(script: Script, file: str, where: int, command: str, arguments: list[Word], why: str,
                 commands: list, index: int) -> list[Finding]:
    allowed = FETCHES.get((file, script.job, script.step, command))
    if allowed is None:
        return [Finding(file, where, f"{why} in job {script.job!r}, step {script.step!r}, which "
                                     "rust/ci/workflow_pins.py FETCHES does not list",
                        "fetch code or tools only by a URL whose download the script checks against a "
                        "literal sha256, and list the step in FETCHES with its reason and digests")]
    if not allowed.sha256:
        return []
    output = _output(arguments)
    if not output or not _checked(commands, index, output, allowed.sha256):
        return [Finding(file, where, f"{why}, and the script does not check {output or 'the download'} against "
                                     "a sha256 FETCHES lists before it next uses it",
                        "follow the download with `if ((Get-FileHash -Algorithm SHA256 -LiteralPath <file>).Hash "
                        "-ne '<digest>') { throw '...' }` (or `echo \"<digest>  <file>\" | sha256sum -c`)")]
    return []


def check_environment(keys: list[yaml.ScalarNode], file: str) -> list[Finding]:
    findings = []
    for key in keys:
        match = PIP_ENVIRONMENT.match(key.value)
        if match and match["name"] not in PIP_ENVIRONMENT_ALLOWED:
            findings.append(Finding(file, key.start_mark.line + 1,
                                    f"env {key.value} configures pip for every command it reaches, which can "
                                    "point an install at another index",
                                    "remove it; pass options on the pip command line"))
    return findings


def check_local_action(item: Uses, file: str, root: Path, seen: set) -> list[Finding]:
    """A local ``./`` action's own steps, read as a workflow's are."""
    line = item.node.start_mark.line + 1
    relative = posixpath.normpath(item.value.strip()[2:])
    if relative.startswith(".."):
        return [Finding(file, line, f"`uses: {item.value}` points outside the checkout", "use a path under it")]
    if relative.startswith(".github/workflows/") and relative.endswith((".yml", ".yaml")):
        return []  # a local reusable workflow: check() reads it as a workflow of its own
    directory = root / relative
    path = next((directory / name for name in ("action.yml", "action.yaml") if (directory / name).is_file()), None)
    if path is None:
        return [Finding(file, line, f"`uses: {item.value}` names no action.yml this guard can read",
                        "commit the action's action.yml")]
    action_file = path.relative_to(root).as_posix()
    if action_file in seen:
        return []
    seen.add(action_file)
    text = path.read_text(encoding="utf-8")
    environment: list = []
    using, uses, scripts = action_parts(text, environment)
    source_lines = text.splitlines()
    findings = check_environment(environment, action_file)
    for nested in uses:
        if nested.value.strip().startswith("./"):
            findings.extend(check_local_action(nested, action_file, root, seen))
        else:
            findings.extend(check_uses(nested, source_lines, action_file))
    for script in scripts:
        findings.extend(check_script(script, source_lines, action_file, root))
    if using not in ("composite", "docker") and not using.startswith("node"):
        findings.append(Finding(action_file, 1, f"local action runs {using!r}, which this guard does not read",
                                "use a composite, node or docker action"))
    return findings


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
    environment: list = []
    uses, scripts = workflow_parts(text, environment)
    findings = check_environment(environment, file)
    seen: set = set()
    for item in uses:
        if item.value.strip().startswith("./"):
            findings.extend(check_local_action(item, file, root, seen))
        else:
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
    resolved, writes, messages = {}, [], []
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
            old = lines[line]
            body = old.rstrip("\r\n")
            # Only a block-style `uses: value  # ref` line is rewritten: in a
            # flow-style step or a value spanning lines the rest of the line
            # is YAML this rewrite would delete.
            if item.node.end_mark.line != line or not re.fullmatch(r"\s*(#.*)?", body[item.node.end_mark.column:]):
                raise RuntimeError(f"{path.relative_to(root).as_posix()}:{line + 1}: `uses: {item.value}` is not "
                                   "alone on a block-style line, so it cannot be rewritten; edit it by hand")
            replaced = old[:item.node.start_mark.column] + new + old[len(body):]
            if replaced != old:
                edits.append((line, replaced))
                messages.append(f"{path.relative_to(root).as_posix()}:{line + 1}: {item.value.strip()} -> {new}")
        for line, replaced in edits:
            lines[line] = replaced
        if edits:
            writes.append((path, "".join(lines), len(edits)))
    # Every file is read and resolved before any is written, so a refusal
    # leaves the checkout as it was.
    for path, text, _ in writes:
        path.write_bytes(text.encode("utf-8"))
    for message in messages:
        print(message, file=out)
    return sum(count for _, _, count in writes)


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
