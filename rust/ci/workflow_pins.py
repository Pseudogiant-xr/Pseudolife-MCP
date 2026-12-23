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
  lists for that step and that source (a URL, this repository's remote,
  its own images), and a download is checked against the sha256
  ``FETCHES`` records for its URL; an entry nothing uses is refused;
- every command a script runs is one this guard recognises by name, each
  with its own rule for its arguments (``PLAIN_COMMANDS`` and the tables
  after it); anything else is refused, because a list of known-bad
  installers is never complete;
- every container image a tracked Dockerfile builds from (but the dated
  evidence ``DOCKERFILE_RECORDS`` lists, which no job builds), a job starts
  (``services:``, each an image or a mapping, and ``container:``, read
  past a ``docker://`` as the runner reads them), a ``docker run``,
  ``compose`` or ``buildx`` command this guard reads starts or reads, or
  ``setup-buildx-action`` runs its build in (each line of its
  ``driver-opts`` read as buildx reads a ``--driver-opt``, and an input it
  does not know, ``append`` among them, refused), is named
  ``<repository>:<tag>@sha256:<index digest>``, is an image this repository
  publishes, or was built and loaded by an earlier command whose failure
  would have stopped the job first (the rules below, and the accepted gaps
  after them); in a Dockerfile also ``scratch``, an earlier stage, or a
  build argument whose default is one of those or a tag ``LOCAL_IMAGES``
  lists. A build (``docker build``, a compose ``build:``,
  ``docker/build-push-action``) is read from its Dockerfile in the checkout,
  whatever the file is called, with the build arguments it passes; one this
  guard cannot read (standard input, a remote or Git context, an inline
  Dockerfile, extra named contexts, a relative path after a directory
  change) is refused, as is one that chooses its BuildKit frontend
  (``BUILDKIT_SYNTAX``) other than by an image pinned by digest, or runs an
  SBOM scanner image (the accepted gaps below name what it does not read).

A ``docker`` command is read only as a plain line of a flat step; the guard
does not work out what shell control flow would do with any other. In a
flat step every operator the scanner meets is a newline, ``;``, ``|``, a
redirection or a line continuation, and no command starts with a keyword
(``if``, ``for``, ``function``, ``{``, ``time``, PowerShell's ``foreach``,
``trap`` and the rest of ``COMPOUND_WORDS``): the scanner records every
construct it meets (a function definition, a subshell, a substitution,
``&&``, ``||``, ``&``, a here-document or here-string, a PowerShell script
block, ``@( )``, call operator or ``--%``), and any it records outside
``FLAT_OPERATORS`` makes the step not flat. A docker command is read when
``docker`` is the first word of a command of such a step, after only
``NAME=value`` words; ``docker buildx imagetools inspect``, written
literally, pulls nothing and is read wherever it stands. Every other
``docker`` or ``docker-compose`` in text a bash or PowerShell step runs is
refused: the lexed text of each command, here-document and redirection
target is split at whitespace and the shell's punctuation, and each piece
is compared by its basename, so one in a function, loop, condition,
substitution, wrapper (``sudo``, ``env``, ``command``) or plain text is
refused. Text a
nested shell runs (``bash -c``, ``eval``, a trap, a here-document fed to a
shell, ``pwsh -Command``) is lexed again as that shell lexes it and every
``docker`` its words name is refused, so quotes and escapes inside the name
(``dock\\er``, ``d""ocker``) do not hide it. Two kinds of word are exempt:
the arguments of an ``echo`` or ``printf`` (PowerShell's ``Write-Host`` or
``Write-Output``) that is a whole line of a flat step with no pipe or
redirection, and the words a read docker command's reader reads itself
(``buildx create``'s ``--driver docker``, a build's ``--build-arg``).

A step runs docker when it names ``docker`` outside such a printed line. In
it, a line whose command, or the command a wrapper on it runs, changes
directory (``DIRECTORY_CHANGES``), runs ``source``, ``.`` or ``eval``,
sets a ``trap`` (``trap -p`` and ``-l`` only print), or may turn
``errexit`` off with ``set`` (an option before ``--`` or the first
positional word), is refused, as is a command named by a variable. A
build, and a ``docker tag``, is credited to
later commands only where its failure stops the job first: a command of a
flat bash or sh step outside a pipeline (GitHub runs both with ``-e``), and
in PowerShell only the step's last command (GitHub checks only the last
exit code); it reaches later steps only when its own step is not
``continue-on-error`` (any value but a literal ``false``), and never a step
whose ``if:`` calls ``always()``, ``failure()`` or ``cancelled()``, which
may run after the build failed. A use of a tag an earlier command built
or retagged without that credit is refused with the reason. Commands that
fetch their image from a
registry first are not credited with a build, among them ``--pull always``
and compose's ``pull`` and pull policies, ``docker run --platform`` and a
compose service with ``platform:`` (the image built may be for another
platform), unless ``--pull never`` or ``pull_policy: never`` forbids any
fetch, ``buildx imagetools create``, and ``buildx create``'s
``--driver-opt image=`` (its docker-container driver pulls first and falls
back to a local image only when the pull fails, buildx v0.39.1).

A name with the prefix ``DOCKER_``, ``COMPOSE_``, ``BUILDX_`` or
``BUILDKIT_`` in a step's text (but for a read build's ``--build-arg``), in
text a nested shell runs, or as an ``env:`` key, is refused unless
``DOCKER_SETTINGS_ALLOWED`` lists it. In step text it counts in upper case
on a runner named only as Linux or macOS, where Docker reads only upper-case
names, and in any case on one that may be Windows or is named by an
expression; an ``env:`` key counts in any case. A name inside a longer one, joined to a ``.`` or ``-``, or a
path component (but for a PowerShell ``env:`` drive), is another name. A
``shell: python`` step and a service container's ``env:`` are not read for
it: the first cannot run docker in a form this guard accepts
(``subprocess`` is refused), and the second
is that container's own environment.

In a docker command, a word the shell rewrites before docker sees it (a
variable or substitution, a ``${{ }}`` expression, a glob, a brace or tilde
expansion, a PowerShell splat) is never read as the literal it looks like
(but an image this repository publishes, ``ghcr.io/<owner>/pseudolife-*``
with ``${OWNER_LC}`` as the owner or a variable in its tag or digest, which
is accepted unresolved, since its own images stay by tag), and a command
named by one is refused in any step (a PowerShell statement that starts
with a splat is a parse error, so it runs nothing). Where docker reads its
options, one the shell may split, or expand into several words (any
rewrite but a leading tilde; an unquoted PowerShell variable too, since
an array becomes several arguments and an unset one none), is refused,
since it may become several words, options among them; one the shell keeps
whole is accepted as
the value of an option that cannot choose an image (``-e``, ``--name``, a
compose project name, a build argument the Dockerfile does not build from),
counts as pulling where it decides a pull (``--pull``), must resolve where
it names an image to start, a tag a build gives, a ``--mount`` or
``--driver-opt`` (a bash variable assigned once before the command from a
value the shell passes as written, with no expansion, substitution or
tilde; a PowerShell one is never read), or a file or a context (a path
under ``$GITHUB_WORKSPACE/``), or is refused, and
where it names an image to remove or retag ends every build's credit. A
build argument's name must be literal wherever a build is read
(``--build-arg``, ``build-push-action``'s ``build-args``, a compose
``args:`` entry), since the name decides whether it chooses an image; a
``--driver-opt`` (read as buildx reads it, one CSV record) or ``docker run
--mount`` this guard cannot read is refused, and so is
``--mount type=image``. Where compose reads its own options and subcommand,
such a word (or a value of one that may split into several words) is
refused, since it may name another compose file, and one among a
subcommand's options counts every service as pulled; and a function named
after a command this guard reads is refused, since a line could run either.

A Dockerfile is read as BuildKit v0.35.2 reads it
(``frontend/dockerfile/parser``): parser directives only at the top, each a
``#`` and a known key; the ``# syntax=`` frontend, as the value's first
word, only from a line whose ``#`` is in the first column, past a first
``#!`` line; an ``escape=`` or ``check=`` also from a line indented by
whitespace, but not past a ``#!`` line; builder flags (``--from=``, ``--mount=``,
``--platform=``) with their quotes and escapes taken out and their names
matched exactly; a mount spec as one CSV record with lower-cased keys (one
this guard cannot read as CSV is refused); and a variable in a ``COPY
--from`` or mount ``from=`` refused, as BuildKit refuses it (its parser
expands no variable there).

Commands other than docker are read where they stand, a function's body
where it is defined and a nested shell's text where it is passed.

The guard reads the parsed workflow (each job's and step's ``uses:`` and
each ``run:`` script, split into commands the way its shell splits them)
and refuses what it does not recognise as pinned: a shell or interpreter
whose script it cannot read (from a pipe, stdin, a variable or a file
outside the checkout), an option before a subcommand it does not know, a
${{ }} expression used as a command or inside a script it would run, a
PowerShell type or member not on its lists, a variable whose name the
script uses other than in one plain assignment and plain reads, a setting
that redirects a fetch (``REDIRECTING_SETTINGS``), a YAML merge key, a
custom ``shell:``, and a script it cannot split. A construct that runs text
and that no workflow here uses (``TEXT_RUNNERS``: ``iex``, ``xargs``; the
command after a lease check's ``--``) is refused outright; one with a live
use is keyed to its step, as ``FETCHES`` and ``VARIABLE_COMMANDS`` are.
``tests/test_workflow_pins.py`` runs it in the ``guards`` job, offline.

The ``guards`` job runs the guard from the pull request's own tree, so a
change meant to evade it can edit it in the same diff; review stops that.
The guard stops an ordinary edit drifting to unpinned code: every plain
idiom (a command behind a wrapper or a pass-through, text handed to an
interpreter, any ordinary assignment syntax) is read or refused. Forms that
exist only to defeat a parser are named gaps, not refused:

- a name built from pieces (``printf 'PIP_%s=...' INDEX_URL >>
  "$GITHUB_ENV"``);
- attribute reach inside inline Python (``shutil.os.system``,
  ``sys.modules['os']``, ``__builtins__.exec``), while a plain ``import
  os`` or ``import subprocess``, ``exec()`` and ``urllib`` stay refused;
- an abbreviated or quoted spelling of an option that runs a program
  (``tar --use-compress-prog=...``, ``sort --compress-prog=...``);
- code an expansion runs from a value the step's text does not hold (bash
  arithmetic or ``${x@P}`` on a variable whose ``env:`` value holds a
  substitution), since the guard reads an ``env:`` block for the names it
  sets, not for code in its values;
- a command name built from pieces at run time (``d=dock; "${d}er" run``)
  in a step that names no docker, where ``VARIABLE_PROGRAMS`` and
  ``VARIABLE_COMMANDS`` still bound what a variable-named command may be.

Its boundary is the workflow text. Accepted gaps, each outside what it
reads:

- a script or program of the checkout that a step runs (``python
  rust/ci/stress.py``, ``ops/acceptance/hosted.py``, a binary the job
  built): what those fetch is pinned, or not, by their own code;
- a script or file a step writes and a later command runs, a requirement
  file a step edits before installing it, and a directory a step puts on
  PATH (``$GITHUB_PATH``, ``$env:PATH``): the guard reads the committed
  text, not what the run makes of it;
- the value of a ${{ }} expression, of an environment variable the runner
  sets (``GITHUB_REPOSITORY``, ``OWNER_LC`` from
  ``GITHUB_REPOSITORY_OWNER``) and the root of a path a variable-named
  command is built from (``$env:GITHUB_WORKSPACE``, ``$env:RUNNER_TEMP``,
  the venv a step made): a command named by a variable runs only as
  ``VARIABLE_PROGRAMS`` or ``VARIABLE_COMMANDS`` allow;
- an action's ``with:`` inputs, which the action itself acts on (but for
  the image ``ACTION_IMAGES`` actions start and the build
  ``docker/build-push-action`` runs), so an image another action pulls by
  default, and one a remote container action or reusable workflow starts
  (none is used today);
- a quoted variable that is empty under Windows PowerShell 5.1 (``shell:
  powershell``), which drops an empty argument, so the words after it shift
  (PowerShell 7.3 and later pass it);
- a compose file no workflow command names (the shipped bundle's), which
  only the tree scan reads for the repositories it lists;
- an image named inside a checkout script's code (the tree scan in
  ``tests/test_image_supply_chain_pins.py`` covers the third-party
  repositories it lists), a reference built from pieces at run time, how
  compose merges several files' settings for one service (each file is
  judged on its own; build contexts resolve from the project directory, as
  compose resolves them), a build step an ``if:`` skips (its tag still
  counts as built for the job's later steps, since the guard does not
  evaluate conditions, and the ordinary form gives the use the build's
  condition), a line of a flat step after an early ``exit`` (read as if it
  runs), a Docker setting named outside the
  workflow text (a composite action's caller, the runner's configuration, a
  compose env file: ``.env`` in the project directory or ``--env-file``)
  or written to ``$GITHUB_ENV`` under a name built at run time, or set in a
  configuration file a step writes (``~/.docker/config.json``,
  ``buildkitd.toml``), which the file-a-step-writes gap above covers, a command
  named by a word this guard cannot read in a step that runs no docker
  (``VARIABLE_PROGRAMS`` and ``VARIABLE_COMMANDS`` still bound what it may
  be), which platforms a pinned index covers (and whether a digest written
  by hand names an index at all: ``check`` is offline, so only ``report``
  and ``write`` ask the registry), and the runner's own Docker
  engine and BuildKit; the OS packages a Dockerfile's ``apt-get upgrade``
  installs at build time;
- the Python patch version ``setup-python`` installs, the Rust toolchain
  ``rustup`` installs from rust-toolchain.toml, OS package managers, and the
  ``cargo`` and ``npm`` builds' resolution from their lock files;
- whether the hashed closures are complete, which the hash-checked install
  itself refuses; and pip skipping a hashed requirement an earlier
  unhashed install already satisfied at the same version. That happens in
  rust.yml's parity jobs (the ONNX fixture after the harness file) and its
  ``stress`` job (the stress fixtures after the harness file), where numpy's
  hash goes unchecked: the order is fixed, because the fixture must replace
  the harness's onnxruntime 1.32.0 with 1.27.0, and the stress fixtures its
  pydantic 2.14.4 with 2.14.0, as before hashes.

Moving a pin is this script's other job. It reads the network only when
asked, and never commits or pushes:

    python rust/ci/workflow_pins.py check
        the guard's findings for this checkout (offline)
    python rust/ci/workflow_pins.py report
        each pinned action's sha and what its commented ref resolves to
        now (GitHub API), each hashed requirement's version, PyPI's
        newest version and whether PyPI's files for the pinned version
        still have the pinned hashes, and each image pin beside the digest
        its tag names now (an anonymous registry HEAD, which is not a pull);
        a lookup that fails is printed UNRESOLVED and the report goes on,
        and it exits 1 when any pin moved, differs, is not an index or
        could not be resolved
    python rust/ci/workflow_pins.py write --action actions/checkout@v5
        point every use of that action at the commit v5 resolves to now
    python rust/ci/workflow_pins.py write --refresh-actions
        re-resolve every action's commented ref (a moved tag)
    python rust/ci/workflow_pins.py write --requirement psycopg==3.3.10
        set that version, with PyPI's hashes, wherever a hashed file pins it
    python rust/ci/workflow_pins.py write --hash-file rust/ci/requirements-x.txt
        (re)write the hashes of every requirement in that file from PyPI
    python rust/ci/workflow_pins.py write --refresh-images
        point every image pin at the index digest its tag names now
    python rust/ci/workflow_pins.py write --image <repository>:<tag>
        point every pin of that repository at that tag's index digest

A ``write`` reads every ref, version, hash and digest it was asked to move,
across every kind, before it writes any file, then prints each change it
made. A changed requirement can need
another dependency version; the hash-checked install in CI refuses a
closure that is incomplete, so run the jobs that install the file.
``GITHUB_TOKEN`` or ``GH_TOKEN``, when set, raises the GitHub API's rate
limit; it is sent only to api.github.com and never printed. A registry's
manifest is asked for only by HEAD, with an anonymous token fetched by GET
from the token service the registry names, and an image pin must name a
multi-platform index, never one platform's manifest.
"""
from __future__ import annotations

import argparse
import json
import os
import posixpath
import re
import shlex
import sys
import urllib.error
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
    """A network read a ``run:`` script may make: what it may fetch
    (``sources``: a full-match pattern for each URL, git remote or image,
    with the sha256 digests the script must check the download against
    when ``checked``)."""
    reason: str
    sources: tuple[tuple[str, tuple[str, ...]], ...]
    checked: bool = False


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
NEXTEST = Fetch("nextest 0.9.146 release archive, checked against its pinned SHA-256", (
    (r"https://get\.nexte\.st/0\.9\.146/windows", NEXTEST_SHA256[:1]),
    (r"https://get\.nexte\.st/0\.9\.146/linux", NEXTEST_SHA256[1:]),
), checked=True)
# This repository: the checkout's own remote, or its URL built from the
# runner's GITHUB_REPOSITORY.
OWN_REPOSITORY = Fetch("this repository's own commits", (
    (r"origin", ()),
    (r"https://github\.com/\$\{?GITHUB_REPOSITORY\}?(?:\.git)?", ()),
))
# The images this repository publishes, under the owner name the job lower-cases
# from GITHUB_REPOSITORY_OWNER into OWNER_LC.
OWN_IMAGES = Fetch("the PostgreSQL images this repository publishes", (
    (r"ghcr\.io/\$\{?OWNER_LC\}?/pseudolife-[a-z0-9-]+(?:[:@][^\s/]+)?", ()),
))
FETCHES = {
    (".github/workflows/rust.yml", "rust", "Install pinned nextest in the runner temporary directory",
     "invoke-webrequest"): NEXTEST,
    (".github/workflows/rust.yml", "stress-build", "Install pinned nextest in the runner temporary directory",
     "invoke-webrequest"): NEXTEST,
    (".github/workflows/rust.yml", "stress", "Install pinned nextest in the runner temporary directory",
     "invoke-webrequest"): NEXTEST,
    (".github/workflows/ci.yml", "scope", "Classify the change", "git fetch"): OWN_REPOSITORY,
    (".github/workflows/hosted-acceptance.yml", "acceptance", "Fetch observation tooling anonymously",
     "git fetch"): OWN_REPOSITORY,
    (".github/workflows/hosted-acceptance.yml", "summary", "Fetch summary tooling anonymously",
     "git fetch"): OWN_REPOSITORY,
    (".github/workflows/release.yml", "images", "Check the pg image keeps the banks' collation libraries",
     "docker pull"): OWN_IMAGES,
}
DOWNLOADERS = {"curl", "wget", "invoke-webrequest", "iwr", "invoke-restmethod", "irm"}
LOOPBACK = re.compile(r"(?i)^(?:https?://)?(?:127\.\d+\.\d+\.\d+|localhost|\[::1\])(?::\d+)?(?:/.*)?$")
# Words that open a compound command or a block; they hide nothing.
SHELL_KEYWORDS = {"if", "then", "else", "elif", "fi", "do", "done", "while", "until", "!", "foreach", "for",
                  "elseif", "try", "catch", "finally", "{", "}", "esac", "switch", "param"}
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
# Settings that redirect where git, curl, pip, npm or cargo fetch from, or
# change which certificates they trust (a proxy with its own CA can alter
# the unhashed gap installs). No workflow here sets one, so each is refused,
# in any case, wherever it is set; a step that came to need one would be
# keyed to its step, as FETCHES is.
REDIRECTING_SETTINGS = re.compile(
    r"(?:HTTPS?|ALL|FTP)_PROXY|SSL_CERT_(?:FILE|DIR)|REQUESTS_CA_BUNDLE|CURL_CA_BUNDLE|NODE_EXTRA_CA_CERTS"
    r"|NODE_TLS_REJECT_UNAUTHORIZED|GIT_CONFIG(?:_\w+)?|GIT_SSL_\w+|GIT_PROXY_\w+|GIT_SSH(?:_COMMAND)?"
    r"|NPM_CONFIG_\w+|CARGO_HTTP_\w+|CARGO_REGISTR(?:Y|IES)_\w+", re.I)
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
    env: dict = field(default_factory=dict)  # the step's own env: (name -> value as written)
    # The step goes on after a failure (continue-on-error other than a
    # literal false), so a build in it may have failed while later steps run.
    fallible: bool = False
    # The step's if: runs it after an earlier step failed (always(),
    # failure() or cancelled(), which drop the implicit success()).
    after_failure: bool = False


@dataclass
class Uses:
    value: str
    node: yaml.ScalarNode


def _environment_keys(*nodes) -> list[yaml.ScalarNode]:
    return [key for node in nodes if isinstance(node, yaml.MappingNode)
            for key, _ in node.value if isinstance(key, yaml.ScalarNode)]


# The status functions that let a step run after an earlier one failed;
# GitHub reads function names in any case.
STATUS_FUNCTION = re.compile(r"(?i)\b(?:always|failure|cancelled)\s*\(")


def _steps(steps_node, job_id: str, shell: str | None, directory: str, runs_on: str, uses: list, scripts: list,
           environment: list):
    for index, step_node in enumerate(steps_node.value if isinstance(steps_node, yaml.SequenceNode) else [], 1):
        step = _mapping(step_node)
        environment.extend(_environment_keys(step.get("env")))
        if isinstance(step.get("uses"), yaml.ScalarNode):
            uses.append(Uses(step["uses"].value, step["uses"]))
        if isinstance(step.get("run"), yaml.ScalarNode):
            name = _scalar(step.get("name")) or _scalar(step.get("id")) or f"step {index}"
            env = {key: _scalar(value) for key, value in _mapping(step.get("env")).items()}
            tolerant = step.get("continue-on-error")
            fallible = tolerant is not None and (_scalar(tolerant) or "").strip().lower() != "false"
            # An expression's string literal is text ('' inside one reads
            # here as two literals side by side, which is the same text).
            condition = re.sub(r"'[^']*'", "''", _text(step.get("if")))
            after_failure = bool(STATUS_FUNCTION.search(condition))
            scripts.append(Script(step["run"].value, step["run"], _scalar(step.get("shell")) or shell,
                                  _scalar(step.get("working-directory")) or directory, job_id, name, runs_on, env,
                                  fallible, after_failure))


def merge_keys(node) -> list[yaml.ScalarNode]:
    """Every YAML merge key (``<<: *base``) under ``node``: the guard reads
    the composed tree, which does not apply merges, so it refuses them."""
    found, stack = [], [node]
    while stack:
        current = stack.pop()
        if isinstance(current, yaml.MappingNode):
            for key, value in current.value:
                if isinstance(key, yaml.ScalarNode) and key.tag == "tag:yaml.org,2002:merge":
                    found.append(key)
                stack.extend([key, value])
        elif isinstance(current, yaml.SequenceNode):
            stack.extend(current.value)
    return found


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
        environment.extend(_environment_keys(job.get("env"), _mapping(job.get("container")).get("env")))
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
    return _scalar(runs.get("using")) or "", uses, scripts, runs.get("image")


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
    quoted: bool = False  # starts with a quoted part, so PowerShell reads it as a string, not a command name
    split: bool = False  # holds an expansion outside quotes, which the shell may split into several words
    # holds unquoted text the shell rewrites before the command sees it: a
    # glob (`*`, `?`, `[...]`), a brace expansion (`{a,b}`, `{1..3}`), a
    # leading `~`, or PowerShell's splat (`@name`)
    expands: bool = False
    whole: bool = False  # its one rewrite is a leading `~`, which yields one word


@dataclass
class Command:
    words: list
    line: int  # 0-based line of the script it starts on
    heredoc: str | None = None
    redirects: list = field(default_factory=list)
    heredoc_literal: bool = True  # its delimiter was quoted, so nothing in it expands
    call: bool = False  # PowerShell's & or . call operator runs its first word as a command
    piped: bool = False  # its standard input is the previous command's output
    array: bool = False  # the whole body of a PowerShell @( ), whose values are data
    pipes_out: bool = False  # its standard output goes to the next command
    redirected: bool = False  # it has a redirection (a file, a descriptor or a here-document)
    nested: bool = False  # it runs inside a substitution or an expansion, not as a line of the script


# The operators a flat step may hold (see check_script): anything else the
# scanner meets is recorded under its own name and makes the step not flat.
FLAT_OPERATORS = frozenset({"newline", ";", "|", "redirection", "continuation"})
# Words that make a command part of a compound one, or change how the
# commands around them run, when they start it.
COMPOUND_WORDS = {
    "bash": frozenset({"if", "then", "else", "elif", "fi", "do", "done", "while", "until", "for", "select", "case",
                       "esac", "function", "time", "coproc", "!", "{", "}"}),
    "pwsh": frozenset({"if", "elseif", "else", "switch", "foreach", "for", "while", "do", "until", "try", "catch",
                       "finally", "trap", "function", "filter", "param", "begin", "process", "end", "data", "class",
                       "enum", "workflow", "parallel", "sequence", "inlinescript", "configuration", "using"}),
}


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
        self.call = self.piped = self.array = False
        self.case_pattern = False  # bash: the next words up to `)` are a case pattern, not a command
        self.expanding = False  # reading only the substitutions of text the shell expands
        self.functions: set[str] = set()
        self.split = False  # the word being read holds an expansion outside quotes
        self.bare: list[str] = []  # the word's unquoted, unescaped characters, in order
        self.bare_first = False  # the word's first character is unquoted and unescaped
        self.quoting = 0  # inside a double-quoted string
        self.redirected = False  # the command being read has a redirection
        # Every operator, keyword and construct met, with the script line of
        # the first: check_script reads a step as flat only when each is one
        # FLAT_OPERATORS lists.
        self.marks: dict[str, int] = {}

    def mark(self, name: str):
        self.marks.setdefault(name, self.line)

    def take(self, inner: "_Scanner"):
        """Adopt the commands, functions and marks an inner scan read (a
        substitution, or text the shell expands): they run nested."""
        for command in inner.commands:
            command.nested = True
        self.commands.extend(inner.commands)
        self.functions |= inner.functions
        for name, line in inner.marks.items():
            self.marks.setdefault(name, line)

    # words and commands
    def add(self, text: str, dynamic: bool = False, quoted: bool = False, bare: bool = False):
        if not self.active and not self.words:
            self.command_line = self.line
        if not self.active:
            self.quoted = quoted
            self.bare_first = bare
        if bare:
            self.bare.append(text)
        self.buffer.append(text)
        self.active = True
        self.dynamic = self.dynamic or dynamic
        self.split = self.split or (dynamic and (not self.quoting or EXPRESSION_MARK in text or "${{ }}" in text))

    def add_quoted(self, text: str):
        """Single-quoted text: literal to the shell, but Actions has already
        put each ${{ }} expression's value into it."""
        self.add(text.replace(EXPRESSION_MARK, "${{ }}"), EXPRESSION_MARK in text, True)

    def expands(self) -> tuple[bool, bool]:
        """(whether the shell rewrites the word being read, whether into one
        word): a glob, a brace expansion or a leading tilde in its unquoted
        text, or a splat; a tilde alone yields one word."""
        bare = "".join(self.bare)
        if self.dialect == "pwsh" and self.bare_first and re.match(r"@[A-Za-z_?]", bare):
            return True, False
        if re.search(r"[*?]|\[[^\]]+\]", bare):
            return True, False
        if self.dialect == "bash" and re.search(r"\{[^{}]*(?:,|\.\.)[^{}]*\}", bare):
            return True, False
        tilde = self.bare_first and bare.startswith("~")
        return tilde, tilde

    def end_word(self):
        if self.active:
            word = Word("".join(self.buffer), self.dynamic, self.quoted, self.split, *self.expands())
            if self.dialect == "pwsh" and word.text == "--%" and not word.quoted:
                self.mark("the stop-parsing token `--%`")  # passes the rest of the line unread
            if self.redirect_next:
                self.redirects.append(word.text)
                self.redirect_next = False
            else:
                self.words.append(word)
        self.buffer, self.active, self.dynamic, self.quoted, self.split = [], False, False, False, False
        self.bare, self.bare_first = [], False

    def end_command(self, piped: bool = False):
        """End the command; ``piped`` when a pipe follows it."""
        self.end_word()
        if self.redirect_next:
            raise ScanError("a redirection names no target")
        if self.dialect == "bash" and self.words and not self.words[0].dynamic:
            head = self.words[0].text
            if head == "case" and self.words[-1].text == "in":
                self.mark("`case`")
                self.case_pattern = True  # a keyword line: its subject's substitutions are already read
                self.words, self.redirects, self.redirected = [], [], False
                return
            if head == "esac":
                self.case_pattern = False
        if self.words and not self.words[0].dynamic and not self.words[0].quoted:
            head = self.words[0].text.lower() if self.dialect == "pwsh" else self.words[0].text
            if head in COMPOUND_WORDS[self.dialect]:
                self.mark(f"`{head}`")
        if self.words or self.redirects:
            self.commands.append(Command(self.words, self.command_line, None, self.redirects, call=self.call,
                                         piped=self.piped, array=self.array, redirected=self.redirected))
            self.piped = False
            if piped:
                self.commands[-1].pipes_out = True
        self.words, self.redirects, self.call, self.redirected = [], [], False, False
        if piped:
            self.piped = True

    def end_list(self):
        """A separator that is not a pipe: the next command reads no pipe."""
        self.end_command()
        self.piped = False

    def substitute(self, body: str, dialect: str | None = None, array: bool = False):
        self.mark("a substitution")
        inner = _Scanner(body, dialect or self.dialect, self.line)
        inner.array = array
        inner.run()
        self.take(inner)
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
                    self.mark("continuation")
                    self.line += 1
                else:
                    self.add(s[self.i + 1:self.i + 2])
                self.i += 2
            elif c == "'":
                end = s.find("'", self.i + 1)
                if end < 0:
                    raise ScanError("an unclosed single quote")
                self.add_quoted(s[self.i + 1:end])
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
                self.mark("newline")
                self.end_command()
                self.line += 1
                self.i += 1
                self.read_heredocs()
            elif c == "&" and s.startswith("&>", self.i):
                self.mark("redirection")
                self.redirected = True
                self.end_word()
                self.i += 3 if s.startswith("&>>", self.i) else 2
                self.redirect_next = True
            elif c == "(" and s.startswith("()", self.i) and not self.dynamic and not self.quoted \
                    and ((self.active and not self.words) or (not self.active and len(self.words) == 1
                                                               and not self.words[0].dynamic
                                                               and not self.words[0].quoted)):
                self.end_word()
                self.mark("a function definition")
                self.functions.add(self.words[0].text)  # name() { ...: a definition, not a call
                self.words = []
                self.i += 2
            elif c == ")" and (self.case_pattern or (len(self.words) >= 3 and self.words[0].text == "case"
                                                     and self.words[2].text == "in")):
                self.end_word()  # a case pattern (on the `case ... in` line too): words, not a command
                self.mark("`case`")
                self.words, self.redirects, self.case_pattern = [], [], False
                self.i += 1
            elif c in ";&|()":
                operator = next((op for op in (";;&", ";;", ";&", "&&", "||", "|&") if s.startswith(op, self.i)), c)
                self.mark({";": ";", "|": "|", "(": "a subshell `( )`", ")": "a subshell `( )`",
                           ";;&": "`case`", ";;": "`case`", ";&": "`case`"}.get(operator, f"`{operator}`"))
                if operator in ("|", "|&"):
                    self.end_command(piped=True)
                else:
                    self.end_list()
                if operator in (";;&", ";;", ";&"):
                    self.case_pattern = True
                self.i += len(operator)
            elif c in "<>":
                self.redirect()
            else:
                self.add(c, bare=True)
                self.i += 1

    def bash_double_quote(self):
        s = self.s
        self.i += 1
        self.add("", quoted=True)
        self.quoting += 1
        while self.i < len(s):
            c = s[self.i]
            if c == '"':
                self.quoting -= 1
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

    def expand(self, text: str, line: int):
        """Read the command substitutions in text the shell expands without
        splitting it into commands: an unquoted here-document's body, the
        inside of ${...} and of $((...))."""
        inner = _Scanner(text, "bash", line)
        inner.expanding = True
        s = inner.s
        while inner.i < len(s):
            c = s[inner.i]
            if c == "\\":
                inner.i += 2
            elif c == "`":
                inner.bash_backtick()
            elif c == "$":
                inner.dollar()
            else:
                inner.line += c == "\n"
                inner.i += 1
        self.take(inner)

    def dollar(self):
        s = self.s
        if self.expanding and s[self.i + 1:self.i + 2] in ("'", '"'):
            self.i += 1  # $'...' and $"..." are plain text where the shell only expands
            return
        if self.dialect == "bash" and s.startswith("$'", self.i):
            self.i += 1
            self.ansi_c_quote()
            return
        if self.dialect == "bash" and s.startswith('$"', self.i):
            self.i += 1  # $"..." is a translatable double-quoted string
            self.bash_double_quote()
            return
        if s.startswith("$((", self.i):
            end = self.close(self.i + 1)
            self.add(s[self.i:end + 1], True)
            if self.dialect == "bash":
                self.expand(s[self.i + 3:end - 1], self.line)  # arithmetic expands $(...) too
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
            if self.dialect == "bash":
                self.expand(s[self.i + 2:end], self.line)  # ${x:-$(...)} runs its substitution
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

    def ansi_c_quote(self):
        """bash's $'...': backslash escapes, decoded, so `$'\\x70ip'` reads as pip."""
        s, j, text = self.s, self.i + 1, []
        escapes = {"a": "\a", "b": "\b", "e": "\x1b", "E": "\x1b", "f": "\f", "n": "\n", "r": "\r", "t": "\t",
                   "v": "\v", "\\": "\\", "'": "'", '"': '"', "?": "?"}
        while j < len(s) and s[j] != "'":
            if s[j] == "\\" and j + 1 < len(s):
                match = re.compile(r"x([0-9A-Fa-f]{1,2})|u([0-9A-Fa-f]{1,4})|U([0-9A-Fa-f]{1,8})|([0-7]{1,3})"
                                   r"|c(.)").match(s, j + 1)
                if match and match.group(5) is None:
                    text.append(chr(int(next(group for group in match.groups()[:4] if group is not None),
                                        8 if match.group(4) else 16)))
                    j = match.end()
                elif s[j + 1] in escapes:
                    text.append(escapes[s[j + 1]])
                    j += 2
                else:
                    raise ScanError(f"an escape in $'...' this guard does not decode: \\{s[j + 1]}")
                continue
            text.append(s[j])
            j += 1
        if j >= len(s):
            raise ScanError("an unclosed $' quote")
        self.add_quoted("".join(text))
        self.line += s.count("\n", self.i, j)
        self.i = j + 1

    def redirect(self):
        """A redirection: dropped, with the file it names."""
        s = self.s
        self.mark("redirection")
        self.redirected = True
        prefix = "".join(self.buffer)
        if self.active and not self.dynamic and (prefix.isdigit() or prefix == "*"):
            self.buffer, self.active = [], False  # a file descriptor prefix (2>, *>)
        self.end_word()
        if s[self.i] in "<>" and s.startswith("(", self.i + 1) and self.dialect == "bash":
            end = self.close(self.i + 1)  # process substitution <(...) or >(...)
            self.mark("a process substitution")
            self.add("<(...)", True)
            self.substitute(s[self.i + 2:end])
            self.i = end + 1
            return
        for operator in ("<<<", "<<-", "<<", "<>", "<&", ">>", ">|", ">&", "<", ">"):
            if s.startswith(operator, self.i):
                break
        self.i += len(operator)
        if operator == "<<<":
            self.mark("a here-string")
        if operator in (">&", "<&"):
            match = re.compile(r"\d+-?|-").match(s, self.i)
            if match:
                self.i = match.end()
                return
        if operator in ("<<", "<<-") and self.dialect == "bash":
            self.mark("a here-document")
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
            owner = self.commands[-1] if self.commands else None
            if not quoted:
                self.expand("\n".join(body), self.line - len(body) - 1)  # an unquoted body runs $(...)
            if owner is not None:
                owner.heredoc = "\n".join(body)
                owner.heredoc_literal = quoted
        self.heredocs = []

    # PowerShell
    def run_pwsh(self):
        s = self.s
        while self.i < len(s):
            c = s[self.i]
            if c == "`":
                rest = s[self.i + 1:self.i + 3]
                if rest.startswith("\n") or rest == "\r\n":
                    self.mark("continuation")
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
                self.mark("an array subexpression `@( )`")
                end = self.close(self.i + 1)
                self.add("@(...)", True)
                self.substitute(s[self.i + 2:end], array=True)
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
                self.mark("newline")
                self.end_command()
                self.line += 1
                self.i += 1
            elif c in "&." and not s.startswith("&&", self.i) and not self.active and not self.words \
                    and (c == "&" or s[self.i + 1:self.i + 2] in (" ", "\t")):
                self.mark("the call operator `&`" if c == "&" else "dot-sourcing `.`")
                self.call = True  # the call operator &, or . (dot-source) followed by a blank
                self.i += 1
            elif c == "|" and not s.startswith("||", self.i):
                self.mark("|")
                self.end_command(piped=True)
                self.i += 1
            elif c in ";|(){}&":
                self.end_list()
                operator = s[self.i:self.i + 2] if s[self.i:self.i + 2] in ("&&", "||") else c
                self.mark({";": ";", "(": "parentheses `( )`", ")": "parentheses `( )`", "{": "a script block `{ }`",
                           "}": "a script block `{ }`"}.get(operator, f"`{operator}`"))
                self.i += len(operator)
            elif c in "<>":
                self.redirect()
            else:
                self.add(c, bare=True)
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
        self.add_quoted("".join(text))
        self.line += s.count("\n", self.i, end)
        self.i = end + 1

    def pwsh_double_quote(self):
        s = self.s
        self.i += 1
        self.add("", quoted=True)
        self.quoting += 1
        while self.i < len(s):
            c = s[self.i]
            if c == '"':
                if s.startswith('""', self.i):
                    self.add('"')
                    self.i += 2
                    continue
                self.quoting -= 1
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
        self.mark("a here-string")
        quote = s[self.i + 1]
        start = s.find("\n", self.i) + 1
        match = re.compile(rf"^[ \t]*{quote}@", re.M).search(s, start)
        if not match:
            raise ScanError("an unclosed here-string")
        body = s[start:match.start()]
        self.add(body.replace(EXPRESSION_MARK, "${{ }}"), quote == '"' or EXPRESSION_MARK in body, True)
        if quote == '"':
            position = 0
            while (begin := body.find("$(", position)) >= 0:
                inner = _Scanner(body, "pwsh")
                end = inner.close(begin + 1)
                self.substitute(body[begin + 2:end])
                position = end + 1
        self.line += s.count("\n", self.i, match.end())
        self.i = match.end()


def scan_step(text: str, dialect: str) -> _Scanner:
    """A script read by the scanner, with its commands and marks;
    ScanError when it cannot be split, nesting past Python's recursion
    limit included."""
    try:
        return _Scanner(text, dialect).run()
    except RecursionError:
        raise ScanError("its substitutions nest deeper than this guard reads") from None


def scan(text: str, dialect: str) -> list[Command]:
    """The commands of a script, in order, as ``dialect`` (bash or pwsh)
    splits them; ScanError when it cannot."""
    return scan_step(text, dialect).commands


def function_names(scanner: _Scanner) -> set[str]:
    """The functions a scanned script defines (bash's ``name()``, and
    ``function name`` in either shell)."""
    names = set(scanner.functions)
    for command in scanner.commands:
        words = command.words
        if len(words) >= 2 and words[0].text.lower() in ("function", "filter") and not words[0].dynamic \
                and not words[0].quoted and not words[1].dynamic:
            names.add(words[1].text.removesuffix("()"))
    return names


def scan_functions(text: str, dialect: str) -> tuple[list[Command], set[str]]:
    """The commands of a script and the functions it defines."""
    scanner = scan_step(text, dialect)
    return scanner.commands, function_names(scanner)


def _basename(text: str) -> str:
    return re.sub(r"\.exe$", "", PurePosixPath(text.replace("\\", "/")).name.lower())


def _strip(words: list[Word]) -> tuple[list[str], list[Word]]:
    """(leading NAME=value assignments, the command's own words)."""
    assignments, index = [], 0
    while index < len(words):
        text = words[index].text
        if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", text, re.S) and not words[index].quoted:
            assignments.append(text)
        elif words[index].dynamic and index + 1 < len(words) and words[index + 1].text in ("=", "+="):
            assignments.append(text)  # PowerShell's $name = <command>
            index += 1
        elif text.lower() not in SHELL_KEYWORDS or words[index].dynamic or words[index].quoted:
            break
        index += 1
    return assignments, words[index:]


# --- What a command may run ---------------------------------------------------
#
# Every command a script runs is named by a word this guard recognises, and
# each recognised name has its own rule for its arguments. Anything else is
# refused, with the name of the list to extend: a list of known-bad commands
# is never complete, so the guard keeps a list of known-good ones.

# Commands that read or change local files, print, test or wait, and run
# nothing their arguments name: accepted with any arguments.
PLAIN_COMMANDS = {
    # POSIX shells and coreutils
    "[", "[[", "test", "true", "false", ":", "exit", "return", "break", "continue", "set", "shift", "unset",
    "export", "local", "readonly", "declare", "read", "wait", "sleep", "cat", "chmod", "chown", "date", "df", "id",
    "mkdir", "rm", "rmdir", "cp", "mv", "ln", "touch", "ls", "head", "tail", "wc", "cut", "sort", "uniq", "tr",
    "basename", "dirname", "realpath", "mktemp", "grep", "sha256sum", "shasum", "which", "type", "pwd", "uname",
    "nproc", "du", "free", "tar", "diff", "tee",
    # PowerShell cmdlets and keywords
    "join-path", "split-path", "resolve-path", "test-path", "get-location", "get-childitem", "get-content",
    "set-content", "add-content", "out-file", "out-null", "out-string", "select-object", "select-string",
    "sort-object", "measure-object", "group-object", "convertfrom-json", "convertto-json", "get-date",
    "get-filehash", "get-command", "get-item", "new-item", "remove-item", "copy-item", "move-item", "rename-item",
    "expand-archive", "start-sleep", "throw", "write-progress",
}
# An option of a plain command that names a program it runs (sort
# --compress-program, tar --to-command, --use-compress-program, --rsh-command).
RUNS_A_PROGRAM = re.compile(r"(?i)--?[\w-]*(?:command|program|exec|script|checkpoint-action|rsh)[\w-]*(?:=|$)")
# Commands that print their arguments.
PRINTERS = {"echo", "printf", "write-host", "write-output", "write-error", "write-warning", "write-verbose",
            "write-information", "write-debug"}
# PowerShell cmdlets that run a script block; it is read where it stands, so
# they take no other argument.
BLOCK_RUNNERS = {"foreach-object", "where-object", "%", "?"}
# Programs with subcommands: what may come before the subcommand, and which
# subcommands are accepted. Global options are (options that take a value,
# flags, exact option-value pairs).
GLOBAL_OPTIONS = {
    "git": ({"-C"}, {"--no-pager", "-P", "--no-optional-locks", "--literal-pathspecs", "--no-replace-objects"},
            {("-c", "credential.helper=")}),
    "cargo": ({"--color"}, {"-q", "--quiet", "-v", "-vv", "--verbose", "--locked", "--offline", "--frozen"}, set()),
    "docker": ({"--log-level", "-l"}, {"-D", "--debug", "--version", "-v"}, set()),
    "rustup": (set(), {"-q", "--quiet", "-v", "--verbose"}, set()),
    "npm": (set(), {"--silent", "-s", "--no-audit", "--no-fund"}, set()),
    "gh": (set(), set(), set()),
    "pseudolife-mcp": (set(), set(), set()),
}
SUBCOMMANDS = {
    # fetch is a network read, checked against FETCHES.
    "git": {"fetch", "diff", "status", "checkout", "init", "rev-parse", "log", "show", "ls-files", "merge-base",
            "cat-file", "describe", "--version", "version"},
    # Builds resolve from Cargo.lock; install and friends fetch a crate by name.
    "cargo": {"build", "check", "clippy", "fmt", "nextest", "run", "test", "metadata", "tree", "doc", "clean",
              "--version", "-V", "version"},
    # pull is a network read checked against FETCHES; the images build, run,
    # compose and buildx start are read by _docker_images.
    "docker": {"build", "buildx", "compose", "run", "pull", "inspect", "image", "images", "logs", "ps", "rm", "tag",
               "version", "info"},
    "rustup": {"toolchain", "show", "--version", "-V"},
    "npm": {"ci", "run", "run-script", "test", "t", "--version", "-v", "ls", "help"},
    "gh": {"api"},
    "pseudolife-mcp": {"lease"},
}
RUSTUP_TOOLCHAIN = {"list", "uninstall", "remove"}
# Commands that run the command in their arguments, with their options:
# (options that take a value, flags). Anything else before the command is
# refused.
WRAPPER_OPTIONS = {
    "sudo": ({"-u", "--user", "-g", "--group", "-C", "-D", "--chdir", "-h", "--host", "-p", "--prompt", "-U",
              "-r", "-t", "-T"}, {"-E", "--preserve-env", "-n", "--non-interactive", "-H", "--set-home", "-S",
                                  "--stdin", "-k", "-K", "-b", "-P", "-A", "--"}),
    "env": ({"-u", "--unset", "-C", "--chdir"}, {"-i", "--ignore-environment", "-0", "--null", "-", "--"}),
    "nice": ({"-n", "--adjustment"}, {"--"}),
    "nohup": (set(), {"--"}),
    "time": ({"-f", "--format", "-o", "--output"}, {"-p", "-a", "-v", "--portability", "--append", "--verbose",
                                                    "--"}),
    "timeout": ({"-s", "--signal", "-k", "--kill-after"}, {"--preserve-status", "--foreground", "-v", "--verbose",
                                                          "--"}),
    "exec": ({"-a"}, {"-c", "-l", "--"}),
    "command": (set(), {"-p", "--"}),
}
# The wrapper options that run the command in another directory.
WRAPPER_DIRECTORY_OPTIONS = {"env": ("-C", "--chdir"), "sudo": ("-D", "--chdir")}
# Commands that run text, or add words to a command, at run time. No
# workflow here uses one, so each is refused outright; a step that came to
# need one would be keyed to its file, job and step, as FETCHES and
# VARIABLE_COMMANDS are.
TEXT_RUNNERS = {
    "iex": ("`iex` runs text as PowerShell, which this guard does not read", "run the commands directly"),
    "invoke-expression": ("`invoke-expression` runs text as PowerShell, which this guard does not read",
                          "run the commands directly"),
    "xargs": ("`xargs` adds the words it reads to the command it runs, so this guard cannot tell what runs",
              "loop over the values in the shell (`for x in ...; do ...; done`)"),
}
DIRECTORY_CHANGES = {"cd", "pushd", "popd", "set-location", "sl", "push-location", "pop-location", "chdir"}
# Python modules `python -m` may run: pip (checked as pip), the standard
# library's venv and the test runner; this repository's own packages (ops.,
# rust.) are scripts called from run:, outside this guard.
PYTHON_MODULES = {"pip", "venv", "pytest"}
CHECKOUT_PACKAGES = ("ops.", "rust.")
VENV_FLAGS = {"--system-site-packages", "--clear", "--without-pip", "--symlinks", "--copies"}
# What inline Python (python -c, a here-document fed to Python, a `shell:
# python` step) may import: modules that neither fetch nor run a program,
# and this repository's own packages.
PYTHON_IMPORTS = {"sys", "shutil", "pathlib", "json", "re"}
PYTHON_CALLS_REFUSED = {"exec", "eval", "compile", "__import__", "getattr", "setattr", "delattr", "globals", "locals",
                        "vars", "breakpoint", "input"}
# PowerShell types and members an expression may use: .NET calls that read
# the clock, the machine, paths and parsed data. Any other type or member is
# refused, because a member call can run code ([scriptblock]::Create, .Invoke(),
# a web client's .DownloadString()).
PWSH_TYPES = {"datetime", "environment", "gc", "io.driveinfo", "math", "version", "system.globalization.isoweek",
              "io.path", "int", "bool", "ref", "string", "double", "long", "stringcomparison",
              "system.stringcomparison"}
PWSH_MEMBERS = {"addminutes", "availablefreespace", "builds", "count", "floor", "full", "fullname",
                "getgcmemoryinfo", "getweekofyear", "getyear", "groups", "hash", "length", "local", "matches",
                "name", "new", "ordinal", "outputs", "parity_any", "path", "pathseparator", "processorcount",
                "push_passed", "result", "round", "rust", "startswith", "endswith", "state", "tolowerinvariant",
                "tostring", "totalavailablememorybytes", "trim", "tryparse", "utcnow", "value", "contains"}
PWSH_TYPE = re.compile(r"(?<![\w\])$])\[([A-Za-z_][\w.]*)(?:\[\])?\]")
PWSH_CHAIN = re.compile(r"(?:\$(?:[A-Za-z_]\w*:)?[A-Za-z_]\w*|\$_|\]|\)|^)((?:\[[^\]]*\]|\.[A-Za-z_]\w*|::[A-Za-z_]\w*)+)")
PWSH_EXPRESSION_START = re.compile(r"[^A-Za-z_\\/~]")
# Programs a variable-named command may be (the last part of its path).
VARIABLE_PROGRAMS = {"pseudolife-stdio", "pseudolife-stdio.exe", "python", "python.exe", "python3", "python3.exe"}
# Commands named by a variable the step's env sets from an expression the
# guard cannot resolve, each keyed by (workflow, job, step, variable) and
# allowed only while the step's env still names that expression.
VARIABLE_COMMANDS = {
    (".github/workflows/rust.yml", "rust", "Replay touched PR goldens", "$env:PRECHECK_PYTHON"):
        "${{ steps.precheck_runtime.outputs.python }}",
}


def _mentions_pip(words: list[Word]) -> bool:
    """Whether a Python command runs pip in a form _pip_call refuses (-Im,
    -mpip, pip.__main__)."""
    for index, word in enumerate(words):
        text = word.text
        if re.fullmatch(r"pip(\d+(\.\d+)*)?(?:\.exe)?", _basename(text)) \
                or re.fullmatch(r"pip(\d+(\.\d+)*)?\.(?:__main__|_internal\S*)", text):
            return True
        following = words[index + 1].text if index + 1 < len(words) else ""
        if re.fullmatch(r"-[A-Za-z]*m", text) and re.fullmatch(r"pip(?:\.\S*)?", following):
            return True
        if re.fullmatch(r"-[A-Za-z]*mpip(?:\.\S*)?", text):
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
    if command.text == "cache" and len(words) > 1 and words[1].text in ("dir", "info", "list", "purge", "remove"):
        return None  # the local wheel cache
    if command.text in ("uninstall", "hash"):
        return None  # removes installed packages, or hashes a local file: fetches nothing
    if command.text != "install":
        return (f"`pip {command.text}` is not a pip command this guard reads (download, wheel, index and config "
                "fetch or redirect what pip installs)",
                "install with `pip install --require-hashes -r <file>`, or use a command that fetches nothing "
                "(list, show, freeze, check, cache, uninstall, hash)")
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
        requirement_text, unreadable = read_checkout_text(path, file)
        if unreadable:
            return unreadable
        parsed = parse_requirements(requirement_text)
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
    only reads the GitHub API or a loopback service). ``arguments`` follow
    the subcommand for git, gh and docker."""
    texts = [word.text for word in arguments]
    if command in DOWNLOADERS:
        urls = [text for text in texts if "://" in text or LOOPBACK.match(text)]
        if urls and all(LOOPBACK.match(url) for url in urls):
            return None
        return f"`{command}` downloads from the network"
    if command == "gh api":
        fields = {"-f", "-F", "--field", "--raw-field", "--input"}
        methods = {texts[i + 1].upper() for i, word in enumerate(texts[:-1]) if word in ("-X", "--method")}
        if not fields & set(texts) and methods <= {"GET"} and not any(
                re.match(r"--(?:field|raw-field|input|method)=", text) for text in texts):
            return None
        return "`gh api` with a method or fields writes through the API"
    if command == "git fetch":
        return "`git fetch` reads from a remote"
    if command == "docker pull":
        return "`docker pull` fetches an image"
    return None


def _subcommand(name: str, arguments: list[Word]) -> int | tuple[str, str]:
    """The index of a program's subcommand in its arguments, past the global
    options it may take; (reason, fix) when an option there is not one this
    guard reads, because an option before a subcommand can hide it or change
    what it fetches (`git -c url.<x>.insteadOf=...`)."""
    values, flags, pairs = GLOBAL_OPTIONS[name]
    index = 0
    while index < len(arguments):
        word, text = arguments[index], arguments[index].text
        if name == "cargo" and index == 0 and re.fullmatch(r"\+[A-Za-z0-9._-]+", text) and not word.dynamic:
            index += 1  # a rustup toolchain override
            continue
        if not text.startswith("-") or word.quoted and not text.startswith("-"):
            break
        if word.dynamic:
            return (f"`{name} {text}` passes an option this guard cannot read before the subcommand",
                    "write the option literally")
        following = arguments[index + 1] if index + 1 < len(arguments) else None
        if text in flags:
            index += 1
        elif text in values and following is not None and "${{" not in following.text:
            index += 2
        elif "=" in text and text.split("=", 1)[0] in values:
            index += 1
        elif following is not None and not following.dynamic and (text, following.text) in pairs:
            index += 2
        else:
            known = sorted([*values, *flags, *(f"{option} {value}" for option, value in pairs)])
            return (f"`{name} {text}` before the subcommand is not an option this guard reads, and such an option "
                    "can change what the subcommand runs or fetches",
                    f"drop it (the options read there are: {', '.join(known) or 'none'}), or teach "
                    "rust/ci/workflow_pins.py GLOBAL_OPTIONS why it is safe")
    return index


def _program(name: str, arguments: list[Word]) -> tuple[str | None, list[Word], tuple[str, str] | None]:
    """(``"<program> <subcommand>"``, the subcommand's arguments, a refusal)
    for a program GLOBAL_OPTIONS lists."""
    start = _subcommand(name, arguments)
    if isinstance(start, tuple):
        return None, [], start
    if start >= len(arguments):
        return None, [], None
    word = arguments[start]
    sub = word.text
    if word.dynamic:
        return None, [], (f"`{name}` runs a subcommand named by {sub!r}, which this guard cannot read",
                          "write the subcommand literally")
    rest = arguments[start + 1:]
    if sub not in SUBCOMMANDS[name]:
        why = {("cargo", "install"): "fetches a crate by a name its registry can move",
               ("git", "clone"): "takes a branch its owner can move",
               ("git", "pull"): "reads from a remote this guard does not bind",
               ("npm", "install"): "may resolve packages outside package-lock.json",
               ("npm", "exec"): "runs a package by a name its registry can move"}.get((name, sub))
        return None, [], (f"`{name} {sub}` " + (why or "is not a subcommand this guard reads"),
                          f"use one of {', '.join(sorted(SUBCOMMANDS[name]))}, or teach rust/ci/workflow_pins.py "
                          "SUBCOMMANDS why this one fetches nothing")
    if name == "rustup" and sub == "toolchain" and (not rest or rest[0].text not in RUSTUP_TOOLCHAIN):
        action = rest[0].text if rest else ""
        return None, [], (f"`rustup toolchain {action}` may install a toolchain",
                          "list or remove toolchains only; rust-toolchain.toml chooses the one CI builds with")
    return f"{name} {sub}", rest, None


def _wrapped(name: str, arguments: list[Word]) -> int | tuple[str, str] | None:
    """Where the command a wrapper runs starts in its arguments; None when it
    runs no command; (reason, fix) for an option this guard does not read."""
    values, flags = WRAPPER_OPTIONS[name]
    index = 0
    while index < len(arguments):
        word, text = arguments[index], arguments[index].text
        if name in ("env", "sudo") and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", text, re.S):
            index += 1  # an environment assignment for the command
            continue
        if not text.startswith("-") or word.quoted:
            break
        if word.dynamic:
            return (f"`{name} {text}` passes an option this guard cannot read", "write the option literally")
        if text == "--":
            index += 1
            break
        if text in flags:
            index += 1
        elif text in values:
            index += 2
        elif "=" in text and text.split("=", 1)[0] in values:
            index += 1
        elif text[:2] in values and len(text) > 2 and not text.startswith("--"):
            index += 1  # a short option with its value attached (-I{})
        elif name == "nice" and re.fullmatch(r"-\d+", text):
            index += 1
        elif name == "command" and text in ("-v", "-V"):
            return None  # a lookup: runs nothing
        else:
            return (f"`{name} {text}` is not an option this guard reads, and it can change what {name} runs",
                    f"drop it, or teach rust/ci/workflow_pins.py WRAPPER_OPTIONS why it is safe")
    if name == "timeout" and index < len(arguments):
        index += 1  # the duration
    return index if index < len(arguments) else None


def _checkout_path(word: Word) -> bool:
    """A literal path to a file of the checkout (a script or a program a job
    built), which this guard does not follow."""
    text = word.text.replace("\\", "/")
    if word.dynamic or word.expands or not text or text.startswith(("-", "/", "~")) or re.match(r"[A-Za-z]:", text):
        return False
    normal = posixpath.normpath(text)
    return normal != ".." and not normal.startswith("../") and text not in ("-",)


def check_python_code(code: str) -> str | None:
    """Why inline Python is refused, or None when it imports only modules
    that neither fetch nor run a program (PYTHON_IMPORTS) and this
    repository's own packages, and calls nothing that runs code it builds."""
    import ast
    try:
        tree = ast.parse(code)
    except SyntaxError as error:
        return f"inline Python this guard cannot parse ({error.msg})"
    for node in ast.walk(tree):
        if isinstance(node, (ast.Import, ast.ImportFrom)):
            names = [alias.name for alias in node.names] if isinstance(node, ast.Import) else [node.module or ""]
            for module in names:
                if module.split(".")[0] not in PYTHON_IMPORTS and not module.startswith(CHECKOUT_PACKAGES) \
                        or (isinstance(node, ast.ImportFrom) and node.level):
                    return (f"inline Python imports {module or '.'!r}, which is not a module this guard knows "
                            "fetches nothing and runs no program")
        elif isinstance(node, ast.Name) and node.id in PYTHON_CALLS_REFUSED:
            return f"inline Python uses {node.id}(), which can run code this guard cannot read"
        elif isinstance(node, ast.Attribute) and node.attr.startswith("__"):
            return f"inline Python reaches {node.attr}, which this guard cannot follow"
    return None


def _pwsh_members(words: list[Word]) -> tuple[str, str] | None:
    """A refusal for a PowerShell type or member this guard does not know:
    a member call can run code (``[scriptblock]::Create(...).Invoke()``)."""
    for word in words:
        if word.quoted:
            continue  # a string's text; a string literal's own members are System.String's
        for match in PWSH_TYPE.finditer(word.text):
            if match[1].lower() not in PWSH_TYPES:
                return (f"PowerShell type [{match[1]}] is not one this guard knows runs no code",
                        "use a type rust/ci/workflow_pins.py PWSH_TYPES lists, or add it there with why it runs "
                        "nothing")
        for match in PWSH_CHAIN.finditer(word.text):
            if not match[1]:
                continue
            for member in re.findall(r"(?:\.|::)([A-Za-z_]\w*)", re.sub(r"\[[^\]]*\]", "", match[1])):
                if member.lower() not in PWSH_MEMBERS:
                    return (f"PowerShell member .{member} is not one this guard knows runs no code",
                            "use a member rust/ci/workflow_pins.py PWSH_MEMBERS lists, or add it there with why it "
                            "runs nothing")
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
    functions: set = field(default_factory=set)
    # (line, name, value or None when not a plain assignment, whether the
    # shell passes that value as written: no expansion, substitution, glob or
    # tilde in it)
    variables: list = field(default_factory=list)
    variable_uses: list = field(default_factory=list)  # (line, variable text, arguments) of variable-named commands
    images: list = field(default_factory=list)  # (line, "built" | "uses", image, where) of docker commands, in order
    text: str = ""  # the step's whole script, for resolving PowerShell variables
    dialect: str = "bash"
    moved: bool = False
    docker: set = field(default_factory=set)  # id() of the commands whose docker command this guard reads
    credited: set = field(default_factory=set)  # id() of those whose build, when it succeeds, is credited
    crediting: bool = False  # the docker command being read is one whose build is credited
    any_case: bool = True  # the step may run on Windows, whose environment names ignore case


def _read_commands(text: str, dialect: str, directory: str, root: Path, read: _Read, offset: int = 0,
                   scanned: tuple | None = None, nested: bool = False):
    """Read each command of a script where it stands; ``scanned`` is the
    script's (commands, functions) when check_script has split it already.
    ``nested`` text is what a shell the script starts runs (`bash -c`,
    `eval`, a here-document fed to a shell, a trap): this guard reads no
    docker command there, and refuses every `docker` its lexed words name,
    however the outer text spelt it, and every Docker setting."""
    if scanned is None:
        try:
            scanned = scan_functions(text, dialect)
        except ScanError as error:
            read.findings.append((offset, f"this script cannot be split into commands as {dialect} reads it "
                                          f"({error}), so what it runs cannot be checked",
                                  "balance its quotes and brackets"))
            return
    commands, functions = scanned
    read.functions |= functions
    for command in commands if nested else []:
        texts = [text for _, text in _texts(command)]
        piece = next((piece for text in texts for piece in _pieces(text) if piece in DOCKER_PIECES), None)
        if piece is not None:
            read.findings.append((offset + command.line, f"`{piece}` appears in text a nested shell runs, {SHAPE}",
                                  FLAT_FIX))
        named = next((name for text in texts for name in docker_settings(text, read.any_case)), None)
        if named is not None:
            read.findings.append((offset + command.line, f"`{named}` {SETTING_PREFIX}",
                                  "leave it unset, or rename it"))
    # Compared as the shell matches a call: PowerShell's `function Docker` or
    # `function global:docker` hides `docker`, and `pip3.11()` hides pip.
    for function in sorted(name for name in functions if _reads_itself(_function_key(name, dialect))):
        read.findings.append((offset, f"the script defines a function named {function!r}, which hides the command "
                                      "this guard reads under that name", "give the function another name"))
    for command in commands:
        _read_one(command, offset + command.line, directory, root, read, dialect)


def _function_key(name: str, dialect: str) -> str:
    """A function's name as its shell matches a call to it: bash's exact
    word; PowerShell's without case or a scope (`global:B` is called `B`)."""
    if dialect == "pwsh":
        return re.sub(r"(?i)^(?:global|script|local|private):", "", name).lower()
    return name


def _recognised() -> set[str]:
    """Every command name the guard has a rule for."""
    return (PLAIN_COMMANDS | PRINTERS | BLOCK_RUNNERS | DIRECTORY_CHANGES | set(WRAPPER_OPTIONS)
            | set(GLOBAL_OPTIONS) | DOWNLOADERS | POSIX_SHELLS | POWERSHELLS
            | set(TEXT_RUNNERS) | {"pip", "pip3", "python", "python3", "py", "source", ".", "eval", "trap"})


def _reads_itself(name: str) -> bool:
    """Whether the guard has a rule for a command run by this name, as its
    dispatch reads it (any pip or Python spelling, `.exe` dropped)."""
    name = _basename(name)
    return name in _recognised() or bool(PIP_WORD.fullmatch(name) or INTERPRETER.fullmatch(name))


PIP_SETTING = re.compile(r"(?i)(?:^|[\s;'\"(]|env:)PIP_(?P<name>[A-Z0-9_]+)\s*=|(?i:env:)PIP_(?P<variable>[A-Z0-9_]+)")


def _pip_settings(texts: list[str]) -> str | None:
    """A text that sets or names a pip setting that can choose what is
    installed or where from: PIP_* written in capitals anywhere, or set in
    any case (Windows reads pip_index_url as PIP_INDEX_URL)."""
    for text in texts:
        names = [match["name"] for match in PIP_ENVIRONMENT.finditer(text)]
        names += [match["name"] or match["variable"] for match in PIP_SETTING.finditer(text)]
        if any(name.upper() not in PIP_ENVIRONMENT_ALLOWED for name in names) \
                or re.search(r"(?i)pip\.(conf|ini)\b", text):
            return text
    return None


SETTING = re.compile(r"(?i)(?:^|[\s;'\"(]|env:)(?P<name>[A-Z_][A-Z0-9_]*)\s*=|(?i:env:)(?P<variable>[A-Z_]\w*)")


def _redirecting(texts: list[str]) -> tuple[str, str] | None:
    """(the text, the setting) where a text sets, or names as $env:, a
    setting REDIRECTING_SETTINGS lists."""
    for text in texts:
        for match in SETTING.finditer(text):
            name = match["name"] or match["variable"]
            if REDIRECTING_SETTINGS.fullmatch(name):
                return text, name
    return None


def _read_one(command: Command, line: int, directory: str, root: Path, read: _Read, dialect: str):
    redirect = _redirecting([word.text for word in command.words])
    if redirect is not None:
        read.findings.append((line, f"`{redirect[0][:60]}` sets or reads {redirect[1]}, a setting that can redirect where "
                                    "a fetch or an install reads from, or which certificates it trusts",
                              "leave it unset; no workflow here needs it, and a step that did would need a rule "
                              "in rust/ci/workflow_pins.py keyed to that step"))
        return
    setting = _pip_settings([*(word.text for word in command.words), *command.redirects])
    if setting is not None:
        read.findings.append((line, f"`{setting[:60]}` sets or names pip configuration, which can point an install "
                                    "at another index",
                              "leave pip's configuration alone; pass options on the pip command line"))
        return
    words = command.words
    if not words:
        return
    head = words[0]
    if dialect == "bash" and not head.dynamic and not head.quoted and head.text in ("for", "select") \
            and len(words) >= 3 and words[2].text == "in":
        read.variables.append((line, words[1].text, None, False))
        return  # a loop's words are data; their substitutions are read already
    if not head.dynamic and not head.quoted and head.text.lower() in ("function", "filter"):
        return  # a declaration; scan_functions collected its name
    assignments, words = _strip(words)
    leading = command.words[:len(command.words) - len(words)]
    for assignment in assignments:
        name, _, value = assignment.partition("=")
        # bash expands a tilde at the start of a value and after a colon, but
        # no glob or brace in an assignment.
        source = next((word for word in leading if word.text == assignment), None)
        literal = source is not None and not source.dynamic and "~" not in value
        read.variables.append((line, name.lstrip("$"), value if not words else None, literal))
    if dialect == "pwsh" and len(command.words) >= 2 and command.words[0].dynamic \
            and command.words[1].text in ("=", "+="):
        read.variables.append((line, command.words[0].text.lstrip("$"), None, False))
    if not words:
        return
    read.commands.append((line, words))
    first = words[0]
    if "${{" in first.text:
        if command.array and len(words) == 1:
            return  # @(${{ matrix.x }}): a matrix value read as data
        read.findings.append((line, f"`{first.text}` runs a ${{{{ }}}} expression as a command, so this guard "
                                    "cannot tell what runs", "name the command literally"))
        return
    if dialect == "pwsh":
        members = _pwsh_members(words)
        if members:
            read.findings.append((line, *members))
            return
        if not command.call and (first.quoted or first.dynamic or PWSH_EXPRESSION_START.match(first.text)):
            return  # an expression: a value, a comparison or an assignment's right side, not a command
    if first.expands:
        read.findings.append((line, f"`{first.text}` names a command by a word the shell rewrites (a glob, a brace or "
                                    "tilde expansion, a splat), so this guard cannot tell what runs",
                              "name the command literally"))
        return
    if first.dynamic:
        _variable_command(command, words, line, directory, root, read)
        return
    name = "." if first.text == "." else _basename(first.text)
    arguments = words[1:]
    if _function_key(first.text, dialect) in {_function_key(function, dialect) for function in read.functions}:
        return  # a function the script defines, read where it is defined
    if name in TEXT_RUNNERS:
        read.findings.append((line, *TEXT_RUNNERS[name]))
        return
    if name in PRINTERS or name in PLAIN_COMMANDS:
        runs = [word.text for word in arguments if not word.quoted and RUNS_A_PROGRAM.match(word.text)
                or (name == "tar" and re.fullmatch(r"-[A-Za-z]*[IF][A-Za-z]*", word.text))]
        if runs:
            read.findings.append((line, f"`{name} {runs[0]}` is an option that runs a program",
                                  "drop the option; run the program as a command of its own"))
        return
    if name in BLOCK_RUNNERS:
        if arguments:
            read.findings.append((line, f"`{first.text}` with arguments other than a script block can call a "
                                        "member this guard cannot read", "pass a script block only"))
        return
    if name in DIRECTORY_CHANGES:
        read.moved = True
        return
    nested = _nested(name, arguments, command, read)
    if nested is not None:
        if isinstance(nested, tuple) and len(nested) == 2 and nested[0] in ("bash", "pwsh"):
            _read_commands(nested[1], nested[0], directory, root, read, line, nested=True)
        elif nested:
            read.findings.append((line, nested, "run it as a step command of its own"))
        return
    if name in WRAPPER_OPTIONS:
        start = _wrapped(name, arguments)
        if isinstance(start, tuple):
            read.findings.append((line, *start))
        elif start is not None:
            inner = Command(arguments[start:], command.line, command.heredoc, [], command.heredoc_literal,
                            call=True, piped=command.piped)
            # `env -C`, `sudo -D` and their long forms run the command in
            # another directory: its relative paths move as after a `cd`.
            changes = WRAPPER_DIRECTORY_OPTIONS.get(name, ())
            moves = any(word.text in changes or word.text.split("=", 1)[0] in changes
                        or (word.text[:2] in changes and not word.text.startswith("--"))
                        for word in arguments[:start])
            saved = read.moved
            read.moved = saved or moves
            try:
                _read_one(inner, line, directory, root, read, dialect)
            finally:
                if moves:
                    read.moved = saved
        return
    if PIP_WORD.fullmatch(name) or INTERPRETER.fullmatch(name):
        _python_or_pip(words, line, directory, root, read, command)
        return
    if name in GLOBAL_OPTIONS:
        program, rest, refusal = _program(name, arguments)
        if refusal:
            read.findings.append((line, *refusal))
            return
        if program == "pseudolife-mcp lease" and any(word.text == "--" for word in rest):
            read.findings.append((line, "`pseudolife-mcp lease ... --` runs the command after `--`, which this guard "
                                        "does not read",
                                  "check the lease alone (`pseudolife-mcp lease check --json <lease>`) and run the "
                                  "command on a line of its own"))
            return
        # Only a docker command check_script found to be a plain command of
        # a flat step (or the literal `imagetools inspect`) is read; every
        # other `docker` is refused there.
        if name == "docker" and program and id(command) in read.docker:
            read.crediting = id(command) in read.credited
            _docker_images(program, rest, line, directory, root, read)
        why = _fetch(program, rest) if program else None
        if why:
            read.fetches.append((len(read.commands) - 1, line, program, rest, why))
        return
    if name in DOWNLOADERS:
        why = _fetch(name, arguments)
        if why:
            read.fetches.append((len(read.commands) - 1, line, name, arguments, why))
        return
    if "/" in first.text.replace("\\", "/") and _checkout_path(first):
        return  # a program or script of the checkout, outside this guard
    read.findings.append((line, f"`{first.text}` is not a command this guard recognises, so it cannot tell whether "
                                "it fetches or runs unpinned code",
                          "use a command rust/ci/workflow_pins.py recognises (PLAIN_COMMANDS and the rules after "
                          "it), or add this one there with the rule its arguments need"))


def _python_or_pip(words: list[Word], line: int, directory: str, root: Path, read: _Read, command: Command,
                   environment: str | None = None):
    pip = _pip_call(words)
    if pip is not None:
        result = check_pip(pip[1], directory, root, read.moved)
        if isinstance(result, tuple):
            read.findings.append((line, *result))
        elif result:
            read.installs.append((line, environment or pip[0], result))
        return
    if _mentions_pip(words):
        read.findings.append((line, f"`{' '.join(word.text for word in words)[:80]}` runs pip in a form this "
                                    "guard cannot read",
                              "call `python -m pip install --require-hashes -r <file>` (or pip/pip3) directly"))
        return
    refusal = _python(_basename(words[0].text), words[1:], command)
    if refusal:
        read.findings.append((line, refusal, "run a checked-in script, a module PYTHON_MODULES lists, or inline "
                                             "code that imports only PYTHON_IMPORTS"))


def _python(name: str, arguments: list[Word], command: Command) -> str | None:
    """Why this Python call is refused, or None: a script file of the
    checkout, a module PYTHON_MODULES lists, or inline code
    check_python_code accepts."""
    index = 0
    while index < len(arguments):
        word, text = arguments[index], arguments[index].text
        if word.dynamic:
            return f"`{name}` is given {text!r}, which this guard cannot read"
        if text == "-c":
            if index + 1 >= len(arguments) or arguments[index + 1].dynamic:
                return f"`{name} -c` runs code built from a variable or substitution, which this guard cannot read"
            return check_python_code(arguments[index + 1].text)
        if text == "-m":
            module = arguments[index + 1].text if index + 1 < len(arguments) else ""
            if index + 1 >= len(arguments) or arguments[index + 1].dynamic:
                return f"`{name} -m` runs a module this guard cannot read"
            if module == "venv":
                for option in arguments[index + 2:]:
                    if option.text.startswith("-") and option.text not in VENV_FLAGS:
                        return f"`venv {option.text}` is not an option this guard reads (--upgrade-deps fetches pip)"
                return None
            if module in PYTHON_MODULES or module.startswith(CHECKOUT_PACKAGES):
                return None
            return (f"`{name} -m {module}` runs a module this guard does not know fetches nothing (PYTHON_MODULES "
                    "lists the ones it does)")
        if text in ("-X", "-W"):
            index += 2
            continue
        if name == "py" and re.fullmatch(r"-\d+(\.\d+)?(-(32|64))?", text):
            index += 1
            continue
        if text in ("--version", "-V", "-VV"):
            return None
        if re.fullmatch(r"-[bBdEIOqsSuvRP]+", text):
            index += 1
            continue
        if text == "-" or text.startswith("-"):
            break
        return None if _checkout_path(word) else f"`{name} {text}` runs a script this guard cannot place"
    if command.heredoc is not None:
        if not command.heredoc_literal and re.search(r"[$`]", command.heredoc):
            return (f"a here-document fed to {name} expands variables or substitutions, which this guard cannot "
                    "read; quote its delimiter (<<'EOF')")
        return check_python_code(command.heredoc)
    if command.piped:
        return f"`{name}` reads its program from a pipe, which this guard cannot read"
    return f"`{name}` runs no script, module or inline code this guard can read"


def _nested(name: str, arguments: list[Word], command: Command, read: _Read):
    """("bash"|"pwsh", script) for a command that runs a script given in its
    words or here-document; a reason when it runs one this guard cannot
    read; "" for one that runs a script file of the checkout (outside this
    guard); None when it is not such a command."""
    texts = [word.text for word in arguments]

    def literal(dialect: str, words: list[Word]):
        # A script built from a variable or a substitution is only known when
        # it runs, so it is refused, never guessed.
        if any(word.dynamic or word.expands for word in words):
            return f"the {name} script here is built from a variable or substitution, which this guard cannot read"
        return (dialect, " ".join(word.text for word in words))

    def stdin(dialect: str):
        if command.heredoc is not None:
            if not command.heredoc_literal and re.search(r"[$`]", command.heredoc):
                return (f"a here-document fed to {name} expands variables or substitutions, which this guard "
                        "cannot read; quote its delimiter (<<'EOF')")
            return (dialect, command.heredoc)
        if command.piped:
            return f"`{name}` reads its script from a pipe, which this guard cannot read"
        return f"`{name}` runs no script this guard can read (no -c script, file or here-document)"

    def script_file(word: Word):
        if not _checkout_path(word):
            return f"`{name} {word.text}` reads a script this guard cannot place in the checkout"
        return ""  # a script of the checkout, outside this guard

    if name in POSIX_SHELLS:
        index = 0
        while index < len(arguments):
            word, text = arguments[index], texts[index]
            if word.dynamic and text.startswith("-"):
                return f"`{name} {text}` passes an option this guard cannot read"
            if re.fullmatch(r"[-+]o|[-+]O|--rcfile|--init-file", text):
                index += 2
                continue
            if re.fullmatch(r"--(?:norc|noprofile|posix|login|noediting|restricted|verbose|debugger)", text):
                index += 1
                continue
            if re.fullmatch(r"[-+][A-Za-z]+", text):
                if "c" in text[1:] and text.startswith("-"):
                    return literal("bash", arguments[index + 1:index + 2]) if index + 1 < len(texts) \
                        else f"`{name} {text}` names no script"
                if "s" in text[1:] or "i" in text[1:]:
                    return stdin("bash")
                index += 1
                continue
            if text == "--":
                index += 1
                if index < len(arguments):
                    return script_file(arguments[index])
                break
            if text.startswith("-") and not word.quoted:
                return f"`{name} {text}` is not a shell option this guard reads"
            return script_file(word)
        return stdin("bash")
    if name in ("source", "."):
        if not arguments:
            return f"`{name}` names no file"
        return script_file(arguments[0])
    if name in POWERSHELLS:
        values = {"-executionpolicy", "-ex", "-ep", "-workingdirectory", "-wd", "-configurationname", "-config",
                  "-outputformat", "-o", "-of", "-inputformat", "-if", "-inp", "-windowstyle", "-w", "-version",
                  "-v", "-settingsfile", "-settings", "-custompipename", "-configurationfile"}
        flags = {"-noprofile", "-nop", "-nologo", "-nol", "-noninteractive", "-noni", "-noexit", "-noe", "-mta",
                 "-sta", "-login", "-l", "-interactive", "-i", "-noprofileloadtime"}
        index = 0
        while index < len(arguments):
            word, lower = arguments[index], texts[index].lower()
            option = lower.split(":")[0]
            if word.dynamic and lower.startswith("-"):
                return f"`{name} {texts[index]}` passes an option this guard cannot read"
            if option in ("-encodedcommand", "-e", "-ec", "-enc", "-encodedarguments", "-ea", "-encodeda"):
                return "an encoded PowerShell command, which this guard cannot read"
            if option in ("-command", "-c", "-com", "-comm", "-comma", "-comman"):
                rest = arguments[index + 1:]
                if [word.text for word in rest] == ["-"]:
                    return stdin("pwsh")
                return literal("pwsh", rest) if rest else f"`{name} -Command` names no script"
            if option in ("-commandwithargs", "-cwa"):
                return literal("pwsh", arguments[index + 1:index + 2]) if index + 1 < len(arguments) \
                    else f"`{name} -CommandWithArgs` names no script"
            if option in ("-file", "-f"):
                return script_file(arguments[index + 1]) if index + 1 < len(arguments) \
                    else f"`{name} -File` names no script"
            if option in values:
                index += 2
                continue
            if option in flags:
                index += 1
                continue
            if lower.startswith("-") and not word.quoted:
                return f"`{name} {texts[index]}` is not a PowerShell option this guard reads"
            if name == "powershell":
                return literal("pwsh", arguments[index:])  # Windows PowerShell reads a bare argument as -Command
            return script_file(word)  # pwsh reads it as -File
        return stdin("pwsh")
    if name == "eval":
        return literal("bash", arguments)
    if name == "trap":
        if not texts or texts[0] in ("-", "-p", "-l", "") or texts[0].startswith("-"):
            return "" if not arguments or not arguments[0].dynamic else literal("bash", arguments[:1])
        return literal("bash", arguments[:1])
    return None


def _resolve_pwsh(text: str, name: str, before: int, depth: int = 0) -> set[str] | str:
    """The values PowerShell variable ``name`` can hold at script line
    ``before``: assigned exactly once in the script, on a line of its own
    before it, from literals, Join-Path, string ``+``, $env:GITHUB_WORKSPACE,
    $env:RUNNER_TEMP, an `if ($IsWindows) { a } else { b }` choice and
    other variables assigned the same way. A reason when it cannot."""
    if depth > 4:
        return f"${name} is built from too many variables"
    other, assignments = _other_use(text, name, "pwsh")
    if other:
        return other
    if len(assignments) != 1:
        return f"${name} is assigned {len(assignments)} times in this script, so its value at the call is not known"
    lines = text.split("\n")  # indexed by counting newlines, so split only at one
    number = text.count("\n", 0, assignments[0])
    assignment = re.fullmatch(rf"\s*\${re.escape(name)}\s*=\s*(?P<value>.+?)\s*", lines[number], re.I)
    if not assignment or ";" in assignment["value"]:
        return f"the assignment of ${name} is not on a line of its own"
    if number >= before:
        return f"${name} is assigned after it is called"
    return _pwsh_value(assignment["value"], text, number, depth)


ASSIGNING = re.compile(r"\s*[-+*/%]?=(?!=)|\+\+|--")  # $x = / += / -= ..., $x++, $x--


def _other_use(text: str, name: str, dialect: str, environment: bool = False) -> tuple[str | None, list[int]]:
    """(why variable ``name`` cannot be resolved, the offsets of its plain
    assignments). Every use of the name in the script must be a plain
    assignment (``name=value`` starting a bash command, ``$name = ...`` in
    PowerShell) or a plain read (``$name``, ``${name}``; for an environment
    variable, ``$env:name`` read only); any other use (``${name:=...}``,
    ``$script:name``, ``[ref]$name``, ``export name=...``, ``read name``,
    ``-OutVariable +name``, ``Set-Variable name``) can change it unseen."""
    flags = re.I if dialect == "pwsh" else 0
    escaped = re.escape(name)
    rule = "which can change it where this guard does not look"
    assignments: list[int] = []
    if environment:
        for match in re.finditer(rf"(?<!\w){escaped}(?!\w)", text, re.I):
            before = text[:match.start()]
            if not re.search(r"(?<![\w{])\$env:$", before, re.I) or ASSIGNING.match(text, match.end()):
                start = before.rfind("\n") + 1
                return f"`{text[start:match.end()].strip()[-60:]}` uses {name} other than as a plain read, {rule}", []
        return None, []
    for match in re.finditer(rf"\$(?P<brace>\{{)?(?:(?P<scope>[A-Za-z_]\w*):)?{escaped}(?!\w)", text, flags):
        scope = (match["scope"] or "").lower()
        if scope == "env" and not match["brace"]:
            continue  # $env:name is another variable
        end = match.end()
        form = match[0]
        if match["brace"]:
            if not text.startswith("}", end):
                return f"`{form}{text[end:end + 12]}` uses ${name} in a form this guard does not read, {rule}", []
            form, end = form + "}", end + 1
        if scope or re.search(r"\[ref\]\s*$", text[:match.start()], re.I):
            return f"`{form}` writes or scopes ${name}, {rule}", []
        if dialect == "pwsh" and ASSIGNING.match(text, end):
            if match["brace"]:
                return f"`{form}` assigns ${name} in a form this guard does not read, {rule}", []
            assignments.append(match.start())
    try:
        commands, _ = scan_functions(text, dialect)
    except ScanError as error:
        return f"this script cannot be split into commands ({error})", []
    for command in commands:
        leading, words = _strip(command.words)
        if dialect == "bash":
            for assignment in leading:
                if assignment.split("=", 1)[0] == name:
                    if words:
                        return f"`{assignment[:60]}` sets {name} for one command only, {rule}", []
                    position = text.find(assignment)
                    assignments.append(position if position >= 0 else 0)
        for word in words[1:]:
            bare = (re.fullmatch(rf"{escaped}(?:\[.*\])?\+?=.*", word.text, re.S) and not word.quoted
                    if dialect == "bash" else False) \
                or re.fullmatch(rf"(?:-\w+:)?\+?{escaped}", word.text, flags)
            if bare:
                return f"`{word.text[:60]}` names {name} in a command, {rule}", []
    return None, assignments


_PWSH_TOKEN = re.compile(r"\s*(?:(?P<single>'(?:[^']|'')*')|(?P<double>\"[^\"$`]*\")|(?P<root>\$env:(?:GITHUB_WORKSPACE|"
                         r"RUNNER_TEMP)\b)|(?P<os>\$Is(?:Windows|Linux|MacOS)\b)|(?P<variable>\$[A-Za-z_]\w*)"
                         r"|(?P<join>Join-Path\b)|(?P<keyword>if|else)\b|(?P<punct>\$\(|[(){}+]))", re.I)


def _pwsh_value(source: str, text: str, before: int, depth: int) -> set[str] | str:
    tokens, position = [], 0
    while position < len(source):
        match = _PWSH_TOKEN.match(source, position)
        if not match or match.end() == position:
            return f"`{source.strip()[:60]}` is not built only from literals, Join-Path and the runner's directories"
        kind = match.lastgroup
        tokens.append((kind, match[kind]))
        position = match.end()
    position = 0

    def expect(value):
        nonlocal position
        if position >= len(tokens) or tokens[position][1].lower() != value:
            raise ValueError(value)
        position += 1

    def term():
        nonlocal position
        kind, value = tokens[position]
        position += 1
        if kind == "single":
            return {value[1:-1].replace("''", "'")}
        if kind == "double":
            return {value[1:-1]}
        if kind == "root":
            return {"<" + value.split(":")[1].lower() + ">"}
        if kind == "variable":
            resolved = _resolve_pwsh(text, value[1:], before, depth + 1)
            if isinstance(resolved, str):
                raise ValueError(resolved)
            return resolved
        if value in ("(", "$("):
            inner = choice()
            expect(")")
            return inner
        raise ValueError(value)

    def total():
        values = term()
        while position < len(tokens) and tokens[position][1] == "+":
            expect("+")
            values = {a + b for a in values for b in term()}
        return values

    def choice():
        nonlocal position
        kind, value = tokens[position]
        if kind == "keyword" and value.lower() == "if":
            position += 1
            expect("(")
            if tokens[position][0] != "os":
                raise ValueError("if")
            position += 1
            expect(")")
            expect("{")
            first = choice()
            expect("}")
            expect("else")
            expect("{")
            second = choice()
            expect("}")
            return first | second
        if kind == "join":
            position += 1
            parent, child = term(), term()
            return {p.rstrip("/\\") + "/" + c.lstrip("/\\") for p in parent for c in child}
        return total()

    try:
        values = choice()
        if position != len(tokens):
            raise ValueError("trailing")
    except (ValueError, IndexError) as error:
        message = str(error)
        if message.startswith("$"):
            return message
        return f"`{source.strip()[:60]}` is not built only from literals, Join-Path and the runner's directories"
    return values


def _variable_command(command: Command, words: list[Word], line: int, directory: str, root: Path, read: _Read):
    """A command named by a variable: accepted only when the guard resolves
    the variable (or VARIABLE_COMMANDS names it) to a program VARIABLE_PROGRAMS
    lists, and its arguments are pip's, a checkout script, or `version`."""
    first, arguments = words[0], words[1:]
    rule = ("a command named by a variable runs only when rust/ci/workflow_pins.py resolves it to "
            "pseudolife-stdio or python (assigned once, before the call, from literals, Join-Path, "
            "$env:GITHUB_WORKSPACE or $env:RUNNER_TEMP) or VARIABLE_COMMANDS names it, and its arguments are "
            "`-m pip ...`, a checkout script, or `version`")
    if read.dialect != "pwsh" or not command.call:
        read.findings.append((line, f"`{first.text}` runs a command named by a variable this guard cannot resolve",
                              rule))
        return
    match = re.fullmatch(r"\$(?:(?P<env>env):)?(?P<name>[A-Za-z_]\w*)", first.text)
    if not match:
        read.findings.append((line, f"`{first.text}` runs a command this guard cannot resolve", rule))
        return
    if match["env"]:
        read.variable_uses.append((line, first.text, arguments))
    else:
        values = _resolve_pwsh(read.text, match["name"], line)
        if isinstance(values, str):
            read.findings.append((line, f"`{first.text}`: {values}", rule))
            return
        bad = sorted(value for value in values if re.split(r"[/\\]", value)[-1].lower() not in VARIABLE_PROGRAMS)
        if bad:
            read.findings.append((line, f"`{first.text}` can be {bad[0]!r}, which is not a program this guard lets a "
                                        "variable name", rule))
            return
    shape = _variable_arguments(arguments)
    if shape == "pip":
        _python_or_pip(words, line, directory, root, read, command, first.text)
    elif shape is None:
        read.findings.append((line, f"`{first.text}` is called with arguments this guard does not accept for a "
                                    "command named by a variable", rule))


def _variable_arguments(arguments: list[Word]) -> str | None:
    texts = [word.text for word in arguments]
    if texts[:2] == ["-m", "pip"]:
        return "pip"
    if arguments and not arguments[0].dynamic and _checkout_path(arguments[0]) \
            and re.match(r"(?:rust|ops)/", arguments[0].text.replace("\\", "/")):
        return "script"
    if texts in (["version"], ["--version"]):
        return "version"
    return None


def _dialects(script: Script) -> list[str] | None:
    """The dialects to read a script in: bash or pwsh, or ["python"] for a
    `shell: python` step; None for any other shell (cmd, or a custom
    command line), which this guard does not read. A default shell is bash
    on Linux and macOS and pwsh on Windows; a runner this guard cannot tell
    is read both ways."""
    if script.shell:
        shell = script.shell.strip()
        if shell in ("bash", "sh"):
            return ["bash"]
        if shell in ("pwsh", "powershell"):
            return ["pwsh"]
        if shell == "python":
            return ["python"]
        return None
    runs_on = script.runs_on.lower()
    windows, posix = "windows" in runs_on, bool(re.search(r"ubuntu|macos|linux", runs_on))
    if windows and not posix:
        return ["pwsh"]
    if posix and not windows:
        return ["bash"]
    return ["bash", "pwsh"]


# --- Where a docker command may stand ---------------------------------------
#
# This guard reads a docker command only as a plain line of a flat step, and
# refuses every other `docker` without working out what the shell would do
# with it (see the module docstring).

DOCKER_PIECES = frozenset({"docker", "docker-compose"})
# A piece of lexed text: what is left between whitespace and the shell's
# punctuation. Its basename, without `.exe` and case-folded, is compared.
PIECE = re.compile(r"""[^\s;&|()<>{}$`"',=]+""")
PWSH_PROVIDER = re.compile(r"(?i)^(?:global|script|local|private|function|alias|variable|env):")
INSPECT = ["buildx", "imagetools", "inspect"]
# The commands whose arguments are only printed, as a whole plain line.
PRINT_LINES = {"bash": frozenset({"echo", "printf"}), "pwsh": frozenset({"write-host", "write-output"})}
# Commands that change what the later lines of the same shell do, or what a
# failure there does (a trap runs its text on an error or at exit).
CHANGES_LATER_LINES = frozenset({"source", "eval", "trap"})
# Why a build or retag of a tag earned no credit, for the refusal of its use.
UNCREDITED = "an earlier command of this job built"
UNSEEN = ("the step goes on after that command fails (it runs in a pipeline, or in PowerShell before the step's "
          "last line)")
FALLIBLE = "its step is continue-on-error, so the job goes on after it fails"
AFTER_FAILURE = ("this step's `if:` calls always(), failure() or cancelled(), so it may run after that command "
                 "failed")
ERREXIT_OFF = re.compile(r"\+[A-Za-z]*e[A-Za-z]*")
NAMED_BY_VARIABLE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*=.*", re.S)
# A name with the prefix of a Docker, Compose, Buildx or BuildKit setting.
# Every name those programs read is upper case letters, digits and `_`, so a
# name joined to a `.` or `-`, or a path component (after `/` or `\`, but for
# a PowerShell drive's `env:\`), is another name.
DOCKER_SETTING = re.compile(r"(?i)(?<![A-Za-z0-9_.-])(?:DOCKER|COMPOSE|BUILDX|BUILDKIT)_[A-Za-z0-9_]*(?![.-])")
# Docker, Compose, Buildx and BuildKit settings a workflow may name, each with
# why it cannot change which image a docker command runs. Every other name
# with one of those prefixes is refused wherever a workflow names it.
DOCKER_SETTINGS_ALLOWED: dict[str, str] = {}


def docker_settings(text: str, any_case: bool) -> list[str]:
    """The names in ``text`` that may set a Docker, Compose, Buildx or
    BuildKit setting: in upper case only, unless ``any_case`` (a runner that
    may be Windows, whose environment names ignore case). A name after an
    escape letter (`\\nDOCKER_HOST=` in printf) is still one."""
    names = []
    for match in re.finditer(r"(?i)(?:DOCKER|COMPOSE|BUILDX|BUILDKIT)_[A-Za-z0-9_]*", text):
        start, name = match.start(), match[0]
        before = text[start - 1] if start else ""
        escaped = start >= 2 and text[start - 2] == "\\" and before.isalpha()
        if before and (re.match(r"[A-Za-z0-9_.-]", before) and not escaped):
            continue
        if before in ("/", "\\") and not text[:start - 1].endswith(":"):
            continue  # a path component, not a setting
        if text[match.end():match.end() + 1] in (".", "-") or (not any_case and not name.isupper()):
            continue
        if name.upper() not in DOCKER_SETTINGS_ALLOWED:
            names.append(name)
    return names
FLAT_FIX = ("run each docker command as a plain line of a flat step: commands joined only by newlines, `;` or `|`, "
            "with no function, loop, condition, `&&` or `||`, subshell, substitution, here-document, wrapper or "
            "eval; put a condition in the step's `if:`")
SHAPE = "a shape this guard does not read"


SETTING_PREFIX = ("has the prefix of Docker, Compose, Buildx and BuildKit settings, so it may set one that changes "
                  "which image a docker command runs")


def _trap_prints(arguments: list[Word]) -> bool:
    """Whether a `trap` only prints (no arguments, `-p` or `-l`) rather than
    setting what runs on a signal or at exit."""
    return not arguments or (not arguments[0].dynamic and not arguments[0].expands
                             and arguments[0].text in ("-p", "-l"))


def _set_turns_errexit_off(arguments: list[Word]) -> bool:
    """Whether `set` may turn errexit off: an option word before `--`, `-`
    or the first positional word that does (`+e`, `+o errexit`), or one this
    guard cannot read."""
    index = 0
    while index < len(arguments):
        word = arguments[index]
        if word.dynamic or word.expands:
            return True
        if word.text in ("--", "-") or not word.text.startswith(("-", "+")):
            return False
        if ERREXIT_OFF.fullmatch(word.text):
            return True
        if "o" in word.text[1:]:  # `-o name`, `-euo pipefail`, `+ox name`: the next word is the option's name
            if word.text.count("o") > 1:
                return True  # several names, a form this guard does not read
            name = arguments[index + 1] if index + 1 < len(arguments) else Word("")
            option = name.text.startswith(("-", "+"))  # read as options, not consumed
            if word.text.startswith("+") and (option or name.text == "errexit" or name.dynamic or name.expands):
                return True  # `+o errexit`, or a `+o` form this guard does not read
            if name.text and not option:
                index += 1
        index += 1
    return False


def _heads(words: list[Word], dialect: str) -> list[tuple[str, list[Word]]]:
    """(name, arguments) of the command a line runs, then of each command a
    wrapper there runs (`command cd`, `sudo -E env X=1 cd`); in bash a
    quoted name is still the command's."""
    heads = []
    while words and not words[0].dynamic and not words[0].expands and (dialect == "bash" or not words[0].quoted):
        name = "." if words[0].text == "." else _basename(words[0].text)
        heads.append((name, words[1:]))
        start = _wrapped(name, words[1:]) if name in WRAPPER_OPTIONS else None
        if not isinstance(start, int):
            break
        words = words[1 + start:]
    return heads


def _pieces(text: str) -> list[str]:
    return [_basename(PWSH_PROVIDER.sub("", piece)) for piece in PIECE.findall(text)]


def _texts(command: Command) -> list[tuple[int | None, str]]:
    """Every text of a command the shell could run, as (word index or None,
    text): its words, its redirection targets and its here-document."""
    texts = [(index, word.text) for index, word in enumerate(command.words)]
    texts += [(None, target) for target in command.redirects]
    if command.heredoc is not None:
        texts.append((None, command.heredoc))
    return texts


def _docker_shape(scanner: _Scanner, dialect: str, read: _Read):
    """Mark the docker commands this guard reads (read.docker) and the builds
    it credits (read.credited); refuse every other `docker`, and in a step
    that runs docker, what changes the directory, names a command by a
    variable, or changes what later lines do."""
    commands = scanner.commands
    off = [(line, name) for name, line in scanner.marks.items() if name not in FLAT_OPERATORS]  # in the order met
    flat = not off
    pieces = {id(command): [(index, piece) for index, text in _texts(command) for piece in _pieces(text)]
              for command in commands}
    # A whole plain line of a flat step that only prints its arguments: what
    # it names is text, not a command.
    printed = {id(command) for command in commands
               if flat and not command.nested and not command.piped and not command.pipes_out
               and not command.redirected and command.heredoc is None and command.words
               and not command.words[0].dynamic and not command.words[0].quoted
               and (command.words[0].text if dialect == "bash" else command.words[0].text.lower())
               in PRINT_LINES[dialect]}
    docker_step = any(piece in DOCKER_PIECES for command in commands if id(command) not in printed
                      for _, piece in pieces[id(command)])
    lines = [command for command in commands if not command.nested]
    for command in commands:
        words, line = command.words, command.line
        start = 0
        while start < len(words) and not words[start].quoted and NAMED_BY_VARIABLE.fullmatch(words[start].text):
            start += 1
        head = words[start] if start < len(words) else None
        accounted, build_arguments = set(), set()
        if head is not None and not head.dynamic and not head.quoted and _pieces(head.text) == ["docker"]:
            following = words[start + 1:start + 4]
            inspect = [word.text for word in following] == INSPECT and not any(word.dynamic for word in following)
            if inspect or (flat and not command.nested):
                read.docker.add(id(command))
                accounted.add(start)
                texts = [word.text for word in words]
                # Words the docker reader reads itself: `buildx create`'s
                # `--driver docker`, and the build arguments build_refusals
                # judges (BUILDKIT_SYNTAX among them).
                if texts[start + 1:start + 3] == ["buildx", "create"]:
                    accounted.update(index for index in range(start + 3, len(words))
                                     if texts[index] == "--driver=docker"
                                     or (texts[index] == "docker" and texts[index - 1] == "--driver"))
                if texts[start + 1:start + 2] == ["build"] or texts[start + 1:start + 3] in (["buildx", "build"],
                                                                                         ["image", "build"]):
                    build_arguments = {index for index in range(start + 1, len(words))
                                       if texts[index].startswith("--build-arg=") or texts[index - 1] == "--build-arg"}
                # GitHub runs bash with -e (and sh with -e), so a failed build
                # stops the step unless a pipeline hides it; PowerShell checks
                # only the last command's exit code.
                if flat and not command.piped and not command.pipes_out \
                        and (dialect == "bash" or command is lines[-1]):
                    read.credited.add(id(command))
        if id(command) in printed:
            accounted.update(range(len(words)))  # text only printed
        stray = next(((index, piece) for index, piece in pieces[id(command)]
                      if piece in DOCKER_PIECES and index not in accounted), None)
        if stray is not None:
            index, piece = stray
            if piece == "docker-compose":
                read.findings.append((line, f"`docker-compose` (Compose v1) is {SHAPE}",
                                      "use `docker compose`, as a plain line of a flat step"))
            elif not flat and index == len(words) - len(_strip(words)[1]) and not words[index].quoted:
                # The first word after assignments and keywords: a docker
                # command, in a step this guard does not read.
                read.findings.append((line, f"`docker` runs in a step that is not flat (it holds {off[0][1]} on "
                                            f"script line {off[0][0] + 1}), {SHAPE}", FLAT_FIX))
            else:
                read.findings.append((line, f"`{piece}` appears here other than as the first word of a plain command "
                                            f"of a flat step, {SHAPE}", FLAT_FIX + ", or reword text that only names it"))
        named = next((name for index, text in _texts(command) if index not in build_arguments
                      for name in docker_settings(text, read.any_case)), None)
        if named is not None:
            read.findings.append((line, f"`{named}` {SETTING_PREFIX}" + (" (in any case, since this step may run on "
                                                                         "Windows, whose environment names ignore "
                                                                         "case)" if not named.isupper() else ""),
                                  "leave it unset, or rename it; a setting this guard reads, or knows cannot change "
                                  "which image runs, joins DOCKER_SETTINGS_ALLOWED in rust/ci/workflow_pins.py with "
                                  "its reason"))
        if not docker_step:
            continue  # a printed line's head (echo, printf) trips none of these
        _, rest = _strip(words)
        if rest and rest[0].dynamic:  # an expanding one is refused in any step
            read.findings.append((line, f"`{rest[0].text}` names a command by a word this guard cannot read, in a "
                                        "step that runs docker",
                                  "name the command literally, or move it to a step that does not run docker"))
        heads = _heads(rest, dialect)
        moving = next((head for head, _ in heads if head in DIRECTORY_CHANGES), None)
        if moving is not None:
            read.findings.append((line, f"`{moving}` changes directory in a step that runs docker, which moves every "
                                        "relative path after it", "set the step's working-directory instead"))
        later = next((head for head, arguments in heads if (head in CHANGES_LATER_LINES or head == ".")
                      and not (head == "trap" and _trap_prints(arguments))), None)
        if later is None:
            later = next((f"set {' '.join(word.text for word in arguments)}" for head, arguments in heads
                          if head == "set" and _set_turns_errexit_off(arguments)), None)
        if later is not None:
            read.findings.append((line, f"`{later}` in a step that runs docker changes what the step's later lines do",
                                  "move it to a step of its own"))


def check_docker_settings(keys: list[yaml.ScalarNode], file: str) -> list[Finding]:
    """An env: key naming a Docker, Compose, Buildx or BuildKit setting that
    DOCKER_SETTINGS_ALLOWED does not list."""
    return [Finding(file, key.start_mark.line + 1,
                    f"env {key.value} {SETTING_PREFIX} (env keys are matched in any case)",
                    "remove it; a setting this guard reads, or knows cannot change which image runs, joins "
                    "DOCKER_SETTINGS_ALLOWED in rust/ci/workflow_pins.py with its reason")
            for key in keys if DOCKER_SETTING.fullmatch(key.value) and key.value.upper() not in DOCKER_SETTINGS_ALLOWED]


def check_script(script: Script, source_lines: list[str], file: str, root: Path,
                 installs: list[PipInstall] | None = None, used: set | None = None,
                 built: set | None = None) -> list[Finding]:
    """The findings of one ``run:`` script; ``built`` collects the image tags
    the job's earlier steps built, which a later docker command may run."""
    dialects = _dialects(script)
    start = _physical_line(script, source_lines, 0, "")
    if dialects is None:
        return [Finding(file, start, f"`shell: {script.shell}` is a shell this guard does not read",
                        "use bash, sh, pwsh, powershell or python")]
    if dialects == ["python"]:
        why = check_python_code(script.text)
        return [Finding(file, start, f"a `shell: python` step: {why}",
                        "import only modules PYTHON_IMPORTS lists, or run a checked-in script")] if why else []
    findings = []
    # Each reading starts from what the job's earlier steps built, and the
    # job keeps a tag's credit only where every reading credits it, with the
    # causes any reading gave for withholding it.
    before = set(built or ())
    readings = []
    for number, dialect in enumerate(dialects):
        runs_on = script.runs_on.lower()
        read = _Read(text=script.text, dialect=dialect,
                     any_case="windows" in runs_on or "${{" in runs_on
                     or not re.search(r"ubuntu|macos|linux", runs_on))
        try:
            scanner = scan_step(script.text, dialect)
        except ScanError:
            scanned = None  # _read_commands reports why
        else:
            _docker_shape(scanner, dialect, read)
            scanned = (scanner.commands, function_names(scanner))
        _read_commands(script.text, dialect, script.directory, root, read, scanned=scanned)
        for line, reason, fix in read.findings:
            findings.append(Finding(file, _physical_line(script, source_lines, line, ""), reason, fix))
        for index, line, command, arguments, why in read.fetches:
            where = _physical_line(script, source_lines, line, "")
            findings.extend(_check_fetch(script, file, where, command, arguments, why, read, index, line, used))
        for line, variable, arguments in read.variable_uses:
            key = (file, script.job, script.step, variable)
            expected = VARIABLE_COMMANDS.get(key)
            name = variable.split(":", 1)[1]
            other, _ = _other_use(script.text, name, "pwsh", environment=True)
            if other:
                findings.append(Finding(file, _physical_line(script, source_lines, line, ""),
                                        f"`{variable}` names the command to run: {other}",
                                        "set it only in the step's env:, and read it only as a plain $env: read"))
            elif expected is None or script.env.get(name) != expected:
                findings.append(Finding(file, _physical_line(script, source_lines, line, ""),
                                        f"`{variable}` names the command to run, and VARIABLE_COMMANDS does not list "
                                        f"it for job {script.job!r}, step {script.step!r} with the env value it has",
                                        "name the program through a variable the script assigns from a literal path, "
                                        "or list it in VARIABLE_COMMANDS"))
            elif used is not None:
                used.add(key)
        job_built = set(before)
        readings.append(job_built)
        # What this step's commands may use: an earlier step's build only when
        # this step cannot run after a failure; what it builds itself, since
        # a failed build stops the step. Its builds reach later steps only
        # when a failure would fail the step.
        step_built = set() if script.after_failure else set(job_built)
        # A tag a command built or retagged without credit is kept beside the
        # credited ones as (UNCREDITED, tag, cause), so that a use of it is
        # refused with that cause.

        def credit(tag: str, unseen: bool):
            if unseen:
                step_built.add((UNCREDITED, tag, UNSEEN))
                job_built.add((UNCREDITED, tag, UNSEEN))
                return
            step_built.add(tag)
            job_built.add(tag if not script.fallible else (UNCREDITED, tag, FALLIBLE))

        def forget(tag: str):
            for kept in (step_built, job_built):
                kept.difference_update({item for item in kept if item == tag
                                        or (isinstance(item, tuple) and item[1] == tag)})

        for line, kind, image, where in read.images:
            if kind in ("built", "built-unseen"):
                credit(local_image(image), kind == "built-unseen")
                continue
            if kind == "removed":
                forget(local_image(image))
                continue
            if kind == "removed-all":
                step_built.clear()
                job_built.clear()
                continue
            if kind in ("retag", "retag-unseen"):
                # A failed retag leaves the target what it was, so an unseen
                # one adds only its cause and keeps an earlier build's credit.
                source, target = image
                if local_image(source) in step_built or image_refusal(source) is None:
                    credit(local_image(target), kind == "retag-unseen")
                else:
                    forget(local_image(target))
                continue
            cause = None
            if kind == "uses" and isinstance(image, str) and local_image(image) not in step_built:
                tag = local_image(image)
                if script.after_failure and tag in job_built:
                    cause = AFTER_FAILURE
                else:
                    cause = next((item[2] for kept in (step_built, job_built) for item in kept
                                  if isinstance(item, tuple) and item[1] == tag), None)
            findings.extend(_script_image_finding(file, _physical_line(script, source_lines, line, ""), where, image,
                                                  kind, step_built, cause))
        if installs is not None and number == 0:
            for line, environment, files in read.installs:
                installs.append(PipInstall(environment, files, not any(f in ACCEPTED_GAP_FILES for f in files),
                                           _physical_line(script, source_lines, line, "")))
    if built is not None:
        built.clear()
        built.update(set.intersection(*({item for item in kept if isinstance(item, str)} for kept in readings)))
        built.update(item for kept in readings for item in kept if isinstance(item, tuple))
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


GIT_FETCH_VALUES = {"--depth", "--deepen", "--shallow-since", "--shallow-exclude", "-j", "--jobs", "--filter",
                    "--refmap", "--negotiation-tip", "-o", "--server-option", "--recurse-submodules-default"}
GIT_FETCH_REFUSED = {"--upload-pack", "--exec"}
DOCKER_PULL_VALUES = {"--platform"}


def _sources(command: str, arguments: list[Word], read: _Read, line: int) -> list[str] | str:
    """What a network read fetches (each URL, the git remote, the image), with
    a variable the same script assigned once, from a literal, resolved; a
    reason when this guard cannot tell."""
    if command in DOWNLOADERS:
        urls = [word for word in arguments if "://" in word.text]
        if not urls:
            return f"`{command}` here names no literal URL"
        return [word.text for word in urls]
    values = GIT_FETCH_VALUES if command == "git fetch" else DOCKER_PULL_VALUES
    index, positional = 0, None
    while index < len(arguments):
        text = arguments[index].text
        if text.split("=", 1)[0] in GIT_FETCH_REFUSED:
            return f"`{command} {text}` runs a program on the remote side"
        if text in values:
            index += 2
            continue
        if text.startswith("-") and not arguments[index].quoted:
            index += 1
            continue
        positional = arguments[index]
        break
    if positional is None:
        return ["origin"] if command == "git fetch" else f"`{command}` names nothing to fetch"
    if not positional.dynamic:
        return [positional.text]
    match = re.fullmatch(r"\$\{?([A-Za-z_]\w*)\}?", positional.text)
    if not match:
        return [positional.text]  # matched as written: the regex decides
    other, _ = _other_use(read.text, match[1], read.dialect)
    if other:
        return f"`{positional.text}`: {other}"
    writes = [entry for entry in read.variables if entry[1] == match[1]]
    if len(writes) != 1 or writes[0][2] is None or writes[0][0] >= line:
        return f"`{positional.text}` is not assigned once from a literal before this {command}"
    return [writes[0][2]]


def _check_fetch(script: Script, file: str, where: int, command: str, arguments: list[Word], why: str,
                 read: _Read, index: int, line: int, used: set | None) -> list[Finding]:
    key = (file, script.job, script.step, command)
    allowed = FETCHES.get(key)
    if allowed is None:
        return [Finding(file, where, f"{why} in job {script.job!r}, step {script.step!r}, which "
                                     "rust/ci/workflow_pins.py FETCHES does not list",
                        "fetch code or tools only by a URL whose download the script checks against a "
                        "literal sha256, and list the step in FETCHES with its reason, source and digests")]
    if used is not None:
        used.add(key)
    sources = _sources(command, arguments, read, line)
    if isinstance(sources, str):
        return [Finding(file, where, f"{why}: {sources}", "name what it fetches literally, or through a variable "
                                                          "assigned once from a literal")]
    digests: tuple[str, ...] = ()
    for source in sources:
        matched = [entry for entry in allowed.sources if re.fullmatch(entry[0], source)]
        if not matched:
            return [Finding(file, where, f"{why} from {source!r}, which FETCHES does not allow for this step "
                                         f"({allowed.reason})",
                            "fetch only what FETCHES lists for the step, or add the source there with its reason")]
        digests += matched[0][1]
    if not allowed.checked:
        return []
    output = _output(arguments)
    if not output or not digests or not _checked(read.commands, index, output, digests):
        return [Finding(file, where, f"{why}, and the script does not check {output or 'the download'} against "
                                     "the sha256 FETCHES lists for its URL before it next uses it",
                        "follow the download with `if ((Get-FileHash -Algorithm SHA256 -LiteralPath <file>).Hash "
                        "-ne '<digest>') { throw '...' }` (or `echo \"<digest>  <file>\" | sha256sum -c`)")]
    return []


def check_environment(keys: list[yaml.ScalarNode], file: str) -> list[Finding]:
    """An env: key that configures pip (in any case: Windows reads
    pip_index_url as PIP_INDEX_URL), that REDIRECTING_SETTINGS lists, or that
    names a Docker, Compose, Buildx or BuildKit setting."""
    findings = []
    for key in keys:
        if REDIRECTING_SETTINGS.fullmatch(key.value):
            findings.append(Finding(file, key.start_mark.line + 1,
                                    f"env {key.value} can redirect where a fetch or an install reads from, or which "
                                    "certificates it trusts, for every command it reaches",
                                    "remove it; no workflow here needs it, and a step that did would need a rule in "
                                    "rust/ci/workflow_pins.py keyed to that step"))
            continue
        match = re.fullmatch(r"(?i)PIP_(?P<name>[A-Z0-9_]+)", key.value)
        if match and match["name"].upper() not in PIP_ENVIRONMENT_ALLOWED:
            findings.append(Finding(file, key.start_mark.line + 1,
                                    f"env {key.value} configures pip for every command it reaches, which can "
                                    "point an install at another index",
                                    "remove it; pass options on the pip command line"))
    return findings + check_docker_settings(keys, file)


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
    text, unreadable = read_checkout_text(path, action_file)
    if unreadable:
        return [Finding(action_file, 1, *unreadable)]
    environment: list = []
    try:
        using, uses, scripts, image = action_parts(text, environment)
    except (yaml.YAMLError, RecursionError) as error:
        return [Finding(action_file, 1, f"{action_file} is not YAML this guard can read ({error})",
                        "fix the action file")]
    source_lines = text.splitlines()
    findings = check_environment(environment, action_file)
    for key in merge_keys(yaml.compose(text, Loader=yaml.SafeLoader)):
        findings.append(Finding(action_file, key.start_mark.line + 1, "a YAML merge key (<<) adds keys this guard "
                                                                      "does not apply", "write the keys out"))
    for nested in uses:
        if nested.value.strip().startswith("./"):
            findings.extend(check_local_action(nested, action_file, root, seen))
        else:
            findings.extend(check_uses(nested, source_lines, action_file))
    built: set = set()  # what the action's earlier steps built, in order
    for script in scripts:
        findings.extend(check_script(script, source_lines, action_file, root, built=built))
    findings.extend(step_images(_mapping(_mapping(yaml.compose(text, Loader=yaml.SafeLoader)).get("runs")).get("steps"),
                                action_file, "this composite action", root))
    if using == "docker":
        named = f" `{image.value}`" if isinstance(image, yaml.ScalarNode) else ""
        findings.append(Finding(action_file, image.start_mark.line + 1 if isinstance(image, yaml.Node) else 1,
                                f"local action runs a container: the runner builds or pulls its runs.image{named} "
                                "by name, which this guard does not pin", "use a composite or node action"))
    elif using != "composite" and not using.startswith("node"):
        findings.append(Finding(action_file, 1, f"local action runs {using!r}, which this guard does not read",
                                "use a composite or node action"))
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
            requirement_text, unreadable = read_checkout_text(root / name, name)
            if unreadable:
                continue  # check_pip refused it
            requirements = parse_requirements(requirement_text).requirements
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


# --- Images ------------------------------------------------------------------
#
# An image named by a tag can change under the same text; one named by its
# digest cannot. Every image a Dockerfile builds from, a workflow starts
# (`services:`, `container:`, `docker run`, `docker compose`) or an action
# starts by default (setup-buildx-action's BuildKit) is one of:
#   - `<repository>:<tag>@sha256:<64 hex>`: the tag says what to refresh it
#     from (`report`, `write --refresh-images`), the digest what runs;
#   - an image this repository publishes (`ghcr.io/pseudogiant-xr/...`, or
#     `ghcr.io/${OWNER_LC}/...` in a release job): its tags are this
#     repository's own;
#   - an image an earlier step of the same job (or of the same composite
#     action) built and loaded (`docker build -t`, or `docker buildx build
#     --load -t`) from a Dockerfile this guard read and passed, and that no
#     later step removed (`docker image rm`, `prune --all`) or pointed at
#     another image (`docker tag`);
#   - in a Dockerfile, `scratch`, an earlier stage, or `${ARG}` whose default
#     is one of the above or a tag LOCAL_IMAGES lists.
# A build (`docker build`, a compose service's `build:`,
# docker/build-push-action) is read only from a Dockerfile of the checkout,
# named literally or under `$GITHUB_WORKSPACE/`, whatever its file name; a
# remote context, standard input, an inline Dockerfile, extra named contexts,
# a registry cache (`cache-from`, compose `cache_from`), a build argument
# that chooses a base or the frontend (`BUILDKIT_SYNTAX`), an SBOM (its
# scanner is an image a tag chooses) and a relative path after a directory
# change are refused. A plain `docker build` runs on the engine's default
# builder, which loads what it builds, unless BUILDX_BUILDER (refused
# wherever a workflow names it) or setup-buildx-action's `install: true`
# sends it elsewhere (https://docs.docker.com/build/builders/). A pull (`compose pull`,
# `--pull always`, a `pull_policy` that fetches) is judged on its own name,
# never as built. A compose service with both `build:` and `image:` pulls
# that image first under compose's default `pull_policy: missing`, so it is
# judged unless `pull_policy: build|never`, `--build`, `--pull never|build`
# or the `build` subcommand shows it is built instead.
# Anything else is refused. Named gaps: an image named inside a checkout
# script's code (tests/test_image_supply_chain_pins.py scans the tree for
# the third-party repositories it lists), a reference built from pieces at
# run time, how compose merges several files, what an action other than the
# ones ACTION_IMAGES and build-push-action pulls by default, a build step
# that an `if:` skips (its tag is still credited to the job's later steps),
# a Docker setting named outside the workflow text (see the module
# docstring), and which platforms a pinned index covers
# (`report` checks only that a digest names an index, because listing its
# platforms would spend a pull).

IMAGE_NAME = r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*(?::[0-9]+)?(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*"
IMAGE_TAG = r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}"
PINNED_IMAGE = re.compile(rf"(?P<image>(?P<name>{IMAGE_NAME}):(?P<tag>{IMAGE_TAG}))@sha256:(?P<digest>[0-9a-f]{{64}})")
IMAGE_TARGET = re.compile(rf"(?P<name>{IMAGE_NAME}):(?P<tag>{IMAGE_TAG})")
OWN_IMAGE = re.compile(r"ghcr\.io/(?:pseudogiant-xr|\$\{?OWNER_LC\}?)/pseudolife-[a-z0-9-]+(?:[:@]\S+)?")
# Tags this repository's own builds produce and nothing pulls: a Dockerfile
# may build on one through a build argument's default.
LOCAL_IMAGES = frozenset({"pseudolife-daemon-rust:checkout", "pseudolife-pg:18", "w3j-daemon-rust:prep"})
# Dockerfiles kept as dated evidence that no job builds, with why.
DOCKERFILE_RECORDS = {
    "evals/results/g2-installed-proofs-20261107/harness/Dockerfile.host":
        "the 7 November 2026 installed-proof harness, kept with its results; no job builds it",
}
# Actions that start an image of their own choosing unless an input names
# one: (input, how the image is named in it). setup-buildx-action's default
# docker-container driver runs buildx's default BuildKit image, which a tag
# chooses; `driver: docker` uses the runner engine's own BuildKit instead.
ACTION_IMAGES = {
    "docker/setup-buildx-action": "driver-opts",
    "docker/setup-qemu-action": "image",
}
# docker/build-push-action's inputs this guard reads or knows choose no
# image; any other input is refused until it is added here (`cache-from`,
# like `docker build --cache-from`, can supply a build's layers from a
# registry, so it is not listed).
BUILD_PUSH_INPUTS = frozenset({
    "context", "file", "build-args", "tags", "push", "load", "platforms", "outputs", "provenance", "sbom", "labels",
    "annotations", "pull", "no-cache", "no-cache-filters", "target", "secrets", "secret-files", "secret-envs",
    "builder", "network", "github-token", "shm-size", "ulimit", "allow", "attests", "call",
    "ssh", "cgroup-parent", "add-hosts", "build-contexts"})
# docker/setup-buildx-action's inputs this guard reads (driver, driver-opts,
# install) or knows choose no BuildKit image; any other input, `append`
# among them (its nodes carry driver options of their own), is refused until
# it is added here.
SETUP_BUILDX_INPUTS = frozenset({
    "version", "driver", "driver-opts", "buildkitd-flags", "buildkitd-config", "buildkitd-config-inline", "use",
    "name", "endpoint", "platforms", "keep-state", "cache-binary", "cleanup", "config", "config-inline", "install"})
# A build context that is not a directory of the checkout.
REMOTE_CONTEXT = re.compile(r"(?i)^(?:[a-z][a-z0-9+.-]*://|git@|github\.com/)|\.git(?:#\S*)?$")
# A path under the checkout a step names through the workspace variable.
WORKSPACE = re.compile(r"\$(?:\{GITHUB_WORKSPACE\}|GITHUB_WORKSPACE)/")
DOCKERFILE_INSTRUCTIONS = frozenset({
    "FROM", "RUN", "CMD", "LABEL", "MAINTAINER", "EXPOSE", "ENV", "ADD", "COPY", "ENTRYPOINT", "VOLUME", "USER",
    "WORKDIR", "ARG", "ONBUILD", "STOPSIGNAL", "HEALTHCHECK", "SHELL"})
# A heredoc as BuildKit reads one: a whole shell word of a RUN, COPY or ADD,
# not inside quotes, of the form BuildKit's own pattern takes
# (`^(\d*)<<(-?)([^<]*)$`); the terminator is the rest with its quotes
# removed. Another word that starts with `<<` is refused.
HEREDOC = re.compile(r"(\d*)<<(-?)([^<]*)")
HEREDOC_START = re.compile(r"\d*<<")
# Compose `build:` keys that choose nothing a build runs from; any other key
# (`cache_from`, `dockerfile_inline`, `additional_contexts`, ...) is refused.
COMPOSE_BUILD_KEYS = frozenset({"context", "dockerfile", "args", "target", "labels", "network", "shm_size",
                                "extra_hosts", "isolation", "privileged", "secrets", "ssh", "tags", "platforms",
                                "no_cache", "pull", "ulimits", "entitlements"})
REFRESH = ("name it as <repository>:<tag>@sha256:<digest of its multi-platform index> (`docker buildx imagetools "
           "inspect <repository>:<tag>` prints it); `python rust/ci/workflow_pins.py write --image "
           "<repository>:<tag>` moves every pin of that repository later")


def local_image(ref: str) -> str:
    """The name Docker stores an image under: `docker.io/`,
    `index.docker.io/` and `library/` folded (`docker.io/library/app` is
    `app`), and `:latest` added to a name with no tag. Build credit is kept
    and compared in this form."""
    if "@" in ref or "$" in ref:
        return ref
    name, colon, tag = ref.rpartition(":")
    if not colon or "/" in tag:
        name, tag = ref, "latest"
    return f"{LOCAL_SPELLING.sub('', name, count=1)}:{tag}"


# The Docker Hub spellings Docker itself folds when it names a local image;
# a mirror's or registry-1's name is another image.
LOCAL_SPELLING = re.compile(r"^(?:(?:docker\.io|index\.docker\.io)/)?(?:library/(?=[^/]+$))?")


def image_refusal(ref: str, built: set | frozenset = frozenset()) -> str | None:
    """Why ``ref`` is not an image this guard accepts, or None."""
    if PINNED_IMAGE.fullmatch(ref) or OWN_IMAGE.fullmatch(ref) or (built and local_image(ref) in built):
        return None
    if "${{" in ref or EXPRESSION_MARK in ref:
        return "a ${{ }} expression names it, so this guard cannot tell what runs"
    if "$" in ref:
        return "a variable names it, so this guard cannot tell what runs"
    if "@sha256:" in ref:
        return "it names a digest without the tag it was pinned from, or a digest that is not 64 hex characters"
    return TAG_MOVES


TAG_MOVES = "its tag can move to another image under the same text"
UNREAD_WORD = "is a word this guard cannot read"


def _script_image_finding(file: str, line: int, where: str, ref: str, kind: str, built,
                          cause: str | None = None) -> list[Finding]:
    """The refusal of an image a docker or compose command starts ("uses"),
    fetches from a registry ("pulls"), reads only from a registry ("reads":
    `buildx imagetools create`, the docker-container driver's image), or may
    fetch because a word this guard
    cannot read decides it (("may-pull", word)), naming the cause: with
    ``cause``, why an earlier command's build of it earned no credit."""
    why = image_refusal(ref, built if kind == "uses" else frozenset())
    if why is None:
        return []
    if isinstance(kind, tuple):
        return [Finding(file, line, f"{where} `{ref}`: `{kind[1]}` {UNREAD_WORD}, and it decides whether this "
                                    f"command pulls the image, so the image counts as pulled: {why}",
                        "write the subcommand and its options literally (a function's \"$@\" is read from each "
                        f"call), or, for a registry image, {REFRESH}")]
    if why != TAG_MOVES:
        return [Finding(file, line, f"{where} `{ref}`: {why}", REFRESH)]
    if kind == "uses" and cause is not None:
        return [Finding(file, line, f"{where} `{ref}`: {UNCREDITED} `{ref}`, but {cause}, so Docker may pull it "
                                    f"by its tag, and {TAG_MOVES}",
                        "build or tag it where its failure stops the job: a plain line of a bash step, or the last "
                        "command of a PowerShell step, in a step that is not continue-on-error, used by a step whose "
                        "`if:` calls no always(), failure() or cancelled()")]
    if kind == "uses":
        return [Finding(file, line, f"{where} `{ref}`: no earlier step of this job built and loaded `{ref}`, so "
                                    f"Docker pulls it by its tag, and {TAG_MOVES}",
                        f"build and load it in an earlier step of this job (`docker build -t {ref}`, or "
                        f"`docker buildx build --load -t {ref}`), or, for a registry image, {REFRESH}")]
    if kind == "reads" and local_image(ref) in built:
        return [Finding(file, line, f"{where} `{ref}`: this command reads only from a registry, never the images "
                                    f"an earlier step built, and {TAG_MOVES}", REFRESH)]
    if local_image(ref) in built:
        return [Finding(file, line, f"{where} `{ref}`: this command fetches it from a registry even though an "
                                    f"earlier step built it, and {TAG_MOVES}",
                        "run the built image without fetching it (drop `--pull always`, the pull policy or the "
                        "`pull` command, or, where a platform is named, add `--pull never` or `pull_policy: never`), "
                        f"or, for a registry image, {REFRESH}")]
    return [Finding(file, line, f"{where} `{ref}`: {why}", REFRESH)]


def _image_finding(file: str, line: int, where: str, ref: str, built=frozenset()) -> list[Finding]:
    why = image_refusal(ref, built)
    return [] if why is None else [Finding(file, line, f"{where} `{ref}`: {why}", REFRESH)]


# Dockerfiles

def _dockerfile_name(path: str) -> bool:
    name = PurePosixPath(path).name.lower()
    return name.startswith(("dockerfile", "containerfile")) or name.endswith((".dockerfile", ".containerfile"))


def read_checkout_text(path: Path, file: str) -> tuple[str | None, tuple[str, str] | None]:
    """(text, None), or (None, (reason, fix)) when ``file`` is not UTF-8:
    every file this guard opens is read here, so a bad one is a finding
    that names it rather than a crash."""
    try:
        return path.read_bytes().decode("utf-8"), None
    except UnicodeDecodeError as error:
        return None, (f"{file} is not UTF-8 text ({error.reason} at byte {error.start}), so this guard cannot "
                      "read it", f"save {file} as UTF-8")


def tracked_files(root: Path) -> list[str]:
    """The checkout's tracked files (git), or every file under ``root`` when
    it is not a git checkout (the tests' temporary trees)."""
    import subprocess

    try:
        done = subprocess.run(["git", "-C", str(root), "ls-files", "-z"], capture_output=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired):
        done = None
    if done is not None and done.returncode == 0 and (root / ".git").exists():
        return sorted(name for name in done.stdout.decode("utf-8").split("\0") if name)
    return sorted(path.relative_to(root).as_posix() for path in root.rglob("*")
                  if path.is_file() and ".git" not in path.relative_to(root).parts)


def _shell_words(text: str) -> list[str]:
    """``text`` split into words at unquoted blanks, each as written (quotes
    kept), so a word's first character says whether it starts quoted."""
    words, current, quote, escaped = [], "", None, False
    for character in text:
        if escaped:
            current, escaped = current + character, False
        elif character == "\\" and quote != "'":
            current, escaped = current + character, True
        elif quote:
            current += character
            quote = None if character == quote else quote
        elif character in "\"'":
            current, quote = current + character, character
        elif character.isspace():
            if current:
                words.append(current)
            current = ""
        else:
            current += character
    return words + ([current] if current else [])


def _csv_fields(text: str) -> list[str] | None:
    """``text`` split as one CSV record, as Go's encoding/csv reads it
    without lazy quotes (BuildKit's mount specs, docker's --mount): a field
    that starts with a quote runs to its closing quote, `""` inside is one
    quote; None for a quote anywhere else, which Go refuses, and for a line
    break outside quotes, since Go (and buildx's csvvalue) reads only the
    first record, so the text after it would be read by this guard alone."""
    fields, index = [], 0
    while True:
        if text.startswith('"', index):
            value, index = [], index + 1
            while True:
                end = text.find('"', index)
                if end < 0:
                    return None
                value.append(text[index:end])
                if text.startswith('""', end):
                    value.append('"')
                    index = end + 2
                    continue
                index = end + 1
                break
            fields.append("".join(value))
            if index == len(text):
                return fields
            if text[index] != ",":
                return None
            index += 1
            continue
        end = text.find(",", index)
        field = text[index:] if end < 0 else text[index:end]
        if '"' in field or "\n" in field or "\r" in field:
            return None
        fields.append(field)
        if end < 0:
            return fields
        index = end + 1


def _builder_flags(rest: str) -> tuple[list[str], str]:
    """(the builder flags, the rest of the line) of a Dockerfile
    instruction's arguments, as BuildKit's extractBuilderFlags reads them
    (v0.35.2, frontend/dockerfile/parser/split_command.go): leading words
    that start with `--`, each with its quotes and `\\` escapes taken out
    (an open quote runs to the end of the line); `--` alone ends them."""
    words, index, length = [], 0, len(rest)
    while True:
        while index < length and rest[index].isspace():
            index += 1
        if index >= length:
            return words, ""
        if not rest.startswith("--", index):
            return words, rest[index:]
        word, quote, blank = [], None, False
        while index < length:
            character = rest[index]
            if quote is None and character.isspace():
                break
            if quote is None and character in "'\"":
                quote, blank = character, True
            elif quote is not None and character == quote:
                quote = None
            elif character == "\\":
                if index + 1 < length:
                    index += 1
                    word.append(rest[index])
            else:
                word.append(character)
            index += 1
        text = "".join(word)
        if text == "--":
            return words, rest[index:]
        if text or blank:
            words.append(text)


# BuildKit's directive pattern; Go's \\s is ASCII whitespace only.
DIRECTIVE = re.compile(r"([a-zA-Z][a-zA-Z0-9]*)[\t\n\f\r ]*=[\t\n\f\r ]*(.+?)[\t\n\f\r ]*")
# What Go's unicode.IsSpace counts as whitespace, which BuildKit trims from
# a directive line; Python's str.strip() also trims U+001C to U+001F.
GO_SPACE = "\t\n\v\f\r \x85\xa0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a" \
           "\u2028\u2029\u202f\u205f\u3000"


def _directive(line: str) -> tuple[str, str] | None:
    """(key, value) of a line BuildKit's DirectiveParser reads as a known
    parser directive: `#` at its first character, then `key=value`."""
    match = DIRECTIVE.fullmatch(line[1:].lstrip(GO_SPACE)) if line.startswith("#") else None
    return (match[1].lower(), match[2]) if match and match[1].lower() in ("syntax", "escape", "check") else None


def _dockerfile_lines(text: str) -> tuple[list[tuple[int, str]], list[tuple[int, str, str]]]:
    """(instructions as (line, text) with continuations joined and comments
    dropped, parser directives as (line, key, value))."""
    directives, instructions = [], []
    # BuildKit splits only at a newline (and drops a carriage return before
    # it): a form feed or Unicode line separator is part of its line.
    lines = [line.removesuffix("\r") for line in text.removeprefix("\ufeff").split("\n")]
    # BuildKit reads parser directives twice (v0.35.2, frontend/dockerfile/
    # parser): each reader takes known `key=value` lines from the top and
    # stops at the first other line. The frontend comes from DetectSyntax,
    # which drops a first `#!` line and needs `#` at the first column; the
    # escape and checks come from Parse, which drops each line's leading
    # whitespace first and keeps a `#!` line, which ends its directives.
    for index in range(1 if lines[0].startswith("#!") else 0, len(lines)):
        found = _directive(lines[index])
        if found is None:
            break
        if found[0] == "syntax":
            directives.append((index + 1, *found))
    for index, line in enumerate(lines):
        found = _directive(line.lstrip(GO_SPACE))
        if found is None:
            break
        if found[0] != "syntax":
            directives.append((index + 1, *found))
    directives.sort()
    index = 0
    while index < len(lines):
        stripped = lines[index].strip()
        if not stripped or stripped.startswith("#"):
            index += 1
            continue
        start, parts = index + 1, []
        while index < len(lines):
            body = lines[index].rstrip()
            index += 1
            if parts and (not body.strip() or body.lstrip().startswith("#")):
                continue  # a comment or blank line inside a continuation is dropped, as Docker drops it
            if body.endswith("\\"):
                parts.append(body[:-1])
                continue
            parts.append(body)
            break
        # BuildKit removes the escape and newline and joins the lines as they
        # are, so `--mount=type=bind,\` + `from=x` is one word.
        joined = " ".join("".join(parts).split())
        instructions.append((start, joined))
        if joined.split(" ", 1)[0].upper() in ("RUN", "COPY", "ADD"):
            # A heredoc's body is data for the instruction, not Dockerfile
            # lines: skip each body to its terminator, in order. A body that
            # never ends is refused, rather than taking the rest of the file.
            for word in _shell_words(joined)[1:]:
                if not HEREDOC_START.match(word):
                    continue
                match = HEREDOC.fullmatch(word)
                terminator = match[3].replace('"', "").replace("'", "") if match else ""
                if not terminator or not re.fullmatch(r"[\w.-]+", terminator):
                    instructions.append((start, f"\0heredoc-word {word}"))
                    continue
                dash = match[2]
                while index < len(lines):
                    body = lines[index]  # compared exactly, as BuildKit compares it
                    index += 1
                    if (body.lstrip("\t") if dash else body) == terminator:
                        break
                else:
                    instructions.append((start, f"\0heredoc {terminator}"))
    return instructions, directives


def check_dockerfile(text: str, file: str) -> list[Finding]:
    """Each base, `COPY --from` / `ADD --from` source and `RUN --mount=from=`
    source of one Dockerfile, and its `# syntax=` frontend."""
    findings = []
    instructions, directives = _dockerfile_lines(text)
    for line, key, value in directives:
        if key == "syntax":
            # BuildKit takes the frontend from the value's first word, up to
            # a space; the rest is passed to the frontend.
            findings += _image_finding(file, line, "the `# syntax=` frontend", value.split(" ", 1)[0])
        elif key != "check":
            findings.append(Finding(file, line, f"the parser directive `# {key}=` is one this guard does not read",
                                    "drop it (an `escape=` directive changes how every line is read)"))
    global_args: dict[str, str | None] = {}
    aliases: set[str] = set()
    stages = 0
    seen_from = False

    def source(line: int, where: str, ref: str, stage: bool):
        lowered = ref.lower()
        if stage and lowered == "scratch":
            return
        if lowered in aliases or (not stage and ref.isdigit() and int(ref) < stages):
            return
        if not stage and re.search(r"\$.", ref):
            # BuildKit v0.35.2 refuses it: COPY --from in dockerfile2llb's
            # toCommand, a mount's from= in instructions/commands_runmount.go.
            findings.append(Finding(file, line, f"{where} `{ref}`: BuildKit does not expand a variable there, "
                                                "so the build fails", "name a stage instead: `FROM ${ARG} AS <name>` "
                                                "with the ARG declared before the first FROM, then `--from=<name>`"))
            return
        variable = re.fullmatch(r"\$\{?([A-Za-z_]\w*)\}?", ref)
        if variable:
            name = variable[1]
            if name not in global_args:
                findings.append(Finding(file, line, f"{where} `{ref}` names a build argument declared before no "
                                                    "FROM", "declare it with `ARG <name>=<default>` before the first FROM"))
            elif global_args[name] is None:
                findings.append(Finding(file, line, f"{where} `{ref}`: ARG {name} has no default, so the image "
                                                    "comes from whoever runs the build",
                                        f"give ARG {name} a default pinned by digest, or one of LOCAL_IMAGES"))
            elif image_refusal(global_args[name]) is not None and global_args[name] not in LOCAL_IMAGES \
                    and global_args[name].lower() not in aliases \
                    and not (stage and global_args[name].lower() == "scratch"):
                findings.append(Finding(file, line, f"{where} `{ref}`: ARG {name}'s default "
                                                    f"`{global_args[name]}`: {image_refusal(global_args[name])}",
                                        REFRESH))
            return
        findings.extend(_image_finding(file, line, where, ref))

    for line, instruction in instructions:
        keyword, _, rest = instruction.partition(" ")
        keyword = keyword.upper()
        words = rest.split()
        flags, arguments = _builder_flags(rest)
        if instruction.startswith("\0heredoc-word "):
            findings.append(Finding(file, line, f"`{instruction.split(' ', 1)[1]}` starts like a heredoc this guard "
                                                "cannot read as one, so it cannot tell which lines are its body",
                                    "write the heredoc as <<NAME, <<-NAME or <<'NAME' alone in its word"))
        elif instruction.startswith("\0heredoc "):
            terminator = instruction.split(" ", 1)[1]
            findings.append(Finding(file, line, f"a heredoc here has no closing `{terminator}` line, so this guard "
                                                "cannot tell where the Dockerfile's instructions start again",
                                    f"end the heredoc with a line `{terminator}`"))
        elif keyword not in DOCKERFILE_INSTRUCTIONS:
            findings.append(Finding(file, line, f"`{instruction.split(' ', 1)[0]}` is not a Dockerfile instruction "
                                                "this guard knows, so it cannot tell what the line builds from",
                                    "fix the instruction's spelling"))
        elif keyword == "ARG":
            for word in words:
                name, equals, default = word.partition("=")
                if not seen_from:
                    global_args[name] = default.strip("\"'") if equals else None
        elif keyword == "FROM":
            seen_from = True
            for flag in flags:
                if flag.partition("=")[0] != "--platform":
                    findings.append(Finding(file, line, f"`FROM {flag}` is an option this guard does not read",
                                            "use only --platform="))
            words = arguments.split()
            if len(words) not in (1, 3) or (len(words) == 3 and words[1].upper() != "AS"):
                findings.append(Finding(file, line, f"`FROM {rest}` is not a FROM this guard reads",
                                        "write FROM [--platform=...] <image> [AS <name>]"))
                continue
            source(line, "the base image", words[0], True)
            if len(words) == 3:
                aliases.add(words[2].lower())
            stages += 1
        elif keyword in ("COPY", "ADD"):
            # BuildKit matches a flag's name exactly; its value is the rest.
            for flag in flags:
                if flag.startswith("--from="):
                    source(line, f"`{keyword} --from=`", flag.split("=", 1)[1], False)
        elif keyword == "RUN":
            for mount in [flag.split("=", 1)[1] for flag in flags if flag.startswith("--mount=")]:
                # A mount spec is one CSV record whose keys BuildKit
                # lower-cases (instructions/commands_runmount.go).
                fields = _csv_fields(mount)
                if fields is None:
                    findings.append(Finding(file, line, f"`RUN --mount={mount}` is a `RUN --mount` this guard cannot "
                                                        "read as BuildKit's CSV, so it cannot tell which image it "
                                                        "mounts", "write the mount without quotes inside a field"))
                    continue
                for key, _, value in (field.partition("=") for field in fields):
                    if key.lower() == "from":
                        source(line, "a `RUN --mount` source", value, False)
        elif keyword == "ONBUILD":
            findings.append(Finding(file, line, "ONBUILD runs an instruction in a later build this guard does not "
                                                "read", "write the instruction in the Dockerfile that needs it"))
    return findings


def dockerfile_base_args(text: str) -> set[str]:
    """The build arguments a Dockerfile's FROM names: a `--build-arg` for one
    of them chooses an image (BuildKit expands none in a COPY or mount
    source, and the guard refuses one there)."""
    instructions, _ = _dockerfile_lines(text)
    refs = []
    for _, instruction in instructions:
        keyword, _, rest = instruction.partition(" ")
        if keyword.upper() == "FROM":
            refs += _builder_flags(rest)[1].split()[:1]
    return {match[1] for ref in refs if (match := re.fullmatch(r"\$\{?([A-Za-z_]\w*)\}?", ref))}


def checkout_path(text: str, dynamic: bool, directory: str = ".") -> str | None:
    """The checkout-relative path a word names: a literal path (from
    ``directory``) or one under `$GITHUB_WORKSPACE/`; None for any other
    variable, an expression or a path outside the checkout."""
    text = text.replace("\\", "/")
    if dynamic or "$" in text:
        match = WORKSPACE.match(text)
        if not match or "$" in text[match.end():] or EXPRESSION_MARK in text:
            return None
        path = posixpath.normpath(text[match.end():])
    else:
        path = posixpath.normpath(posixpath.join(directory, text))
    return None if path == ".." or path.startswith("../") or posixpath.isabs(path) else path


def build_refusals(dockerfile: str, arguments: dict[str, str | None], where: str, root: Path) -> list[tuple[str, str]]:
    """(reason, fix) for each thing this guard cannot accept in a build from
    the checkout's ``dockerfile``: a file it does not have, one this guard
    refuses, or a build argument (name -> value, None when it cannot be
    read) that chooses an image the Dockerfile builds from."""
    path = root / dockerfile
    if not path.is_file():
        return [(f"{where} builds from {dockerfile}, a Dockerfile the checkout does not have",
                 "build from a Dockerfile of the checkout")]
    text, unreadable = read_checkout_text(path, dockerfile)
    if unreadable:
        return [(f"{where}: {unreadable[0]}", unreadable[1])]
    # A build argument's name decides whether it chooses a base image or the
    # frontend, so a name this guard cannot read is refused whatever it holds.
    refusals = [(f"{where} passes a build argument whose name this guard cannot read (`{name}`), and its name "
                 "decides whether it chooses an image the build runs", "name each build argument literally")
                for name in arguments if not name or re.search(r"[$`\x01]|@\(|<\(", name)]
    refusals += _frontend_refusals(arguments, where)
    found = check_dockerfile(text, dockerfile)
    if found:
        return refusals + [(f"{where} builds from {dockerfile}:{found[0].line}, which this guard refuses: "
                            f"{found[0].reason}", found[0].fix)]
    for name in sorted(dockerfile_base_args(text) & set(arguments)):
        value = arguments[name]
        if value is None or image_refusal(value) is not None and value not in LOCAL_IMAGES:
            refusals.append((f"{where} passes {name}={value if value is not None else '<unreadable>'}, which "
                             f"chooses the image ARG {name} builds from",
                             "drop the override, or pass a pinned <repository>:<tag>@sha256:<digest> literally"))
    return refusals


def _frontend_refusals(arguments: dict[str, str | None], where: str) -> list[tuple[str, str]]:
    """BUILDKIT_SYNTAX chooses the frontend image the build runs, as a
    `# syntax=` directive does: only a pinned image is accepted."""
    if "BUILDKIT_SYNTAX" not in arguments:
        return []
    value = arguments["BUILDKIT_SYNTAX"]
    if value is not None and image_refusal(value) is None:
        return []
    return [(f"{where} passes BUILDKIT_SYNTAX={value if value is not None else '<unreadable>'}, which chooses the "
             "BuildKit frontend image the build runs, as `# syntax=` does",
             "drop it, or pass a pinned <repository>:<tag>@sha256:<digest> literally")]


SBOM = ("generates an SBOM, which runs a scanner image (docker/buildkit-syft-scanner unless a generator is named) "
        "that a tag chooses")


def check_dockerfiles(root: Path = ROOT) -> list[Finding]:
    findings = []
    tracked = tracked_files(root)
    for path in tracked:
        if not _dockerfile_name(path) or path in DOCKERFILE_RECORDS:
            continue
        text, unreadable = read_checkout_text(root / path, path)
        findings.extend([Finding(path, 1, *unreadable)] if unreadable else check_dockerfile(text, path))
    for path in sorted(set(DOCKERFILE_RECORDS) - set(tracked)):
        findings.append(Finding("rust/ci/workflow_pins.py", 1, f"DOCKERFILE_RECORDS lists {path}, which the "
                                                               "checkout no longer has",
                                "remove that entry from DOCKERFILE_RECORDS"))
    return findings


# Workflow images: services, container and the images actions start.

def check_workflow_images(text: str, file: str, root: Path = ROOT) -> list[Finding]:
    findings = []
    workflow = _mapping(yaml.compose(text, Loader=yaml.SafeLoader))
    for job_id, job_node in _mapping(workflow.get("jobs")).items():
        job = _mapping(job_node)
        container = job.get("container")
        nodes = [("the job container", container if isinstance(container, yaml.ScalarNode)
                  else _mapping(container).get("image"))]
        # The runner reads a service as an image string or a mapping with
        # `image:`, and `services:` itself may be an expression.
        services = job.get("services")
        if services is not None and not isinstance(services, yaml.MappingNode) \
                and not (isinstance(services, yaml.ScalarNode) and services.tag.endswith(":null")):
            findings.append(Finding(file, services.start_mark.line + 1,
                                    f"the services of job {job_id!r} are not a mapping this guard can read (an "
                                    "expression or another node), so the images they start cannot be checked",
                                    "write each service out under `services:`, its image named by tag and digest"))
        for name, service in _mapping(services).items():
            if isinstance(service, yaml.ScalarNode):
                nodes.append((f"the service {name!r}", service))
            elif isinstance(service, yaml.MappingNode):
                nodes.append((f"the service {name!r}", _mapping(service).get("image")))
            else:
                findings.append(Finding(file, service.start_mark.line + 1,
                                        f"the service {name!r} in job {job_id!r} is not an image or a mapping this "
                                        "guard can read", "write it as an image reference or a mapping with `image:`"))
        for where, node in nodes:
            if node is None:
                continue
            value = _scalar(node)
            if value is None:
                findings.append(Finding(file, node.start_mark.line + 1, f"{where} in job {job_id!r} is not a plain "
                                                                        "image reference", REFRESH))
                continue
            # The runner strips a `docker://` prefix and reads the image after it.
            findings.extend(_image_finding(file, node.start_mark.line + 1, f"{where} in job {job_id!r}",
                                           value.strip().removeprefix("docker://")))
        findings.extend(step_images(job.get("steps"), file, f"job {job_id!r}", root))
    return findings


def step_images(steps, file: str, where: str, root: Path = ROOT) -> list[Finding]:
    """The images the actions of a job's or a composite action's steps start
    or build: ACTION_IMAGES' defaults and docker/build-push-action's build."""
    findings = []
    for step_node in steps.value if isinstance(steps, yaml.SequenceNode) else []:
        step = _mapping(step_node)
        action = (pinned_action(_scalar(step.get("uses")) or "") or "").lower()
        inputs = _mapping(step.get("with"))
        if action == "docker/build-push-action":
            line = step["uses"].start_mark.line + 1
            for reason, fix in _build_push_refusals(inputs, where, root):
                findings.append(Finding(file, line, reason, fix))
            continue
        if action not in ACTION_IMAGES:
            continue
        line = step["uses"].start_mark.line + 1
        if action == "docker/setup-buildx-action" and (_scalar(inputs.get("driver")) or "").strip() == "docker":
            continue
        install = inputs.get("install")
        if action == "docker/setup-buildx-action" and install is not None and \
                (_scalar(install) or "").strip().lower() != "false":
            findings.append(Finding(file, line, f"`{action}` in {where} sets `install: true`, which sends a plain "
                                                "`docker build` to this builder, and it keeps what it builds in its "
                                                "cache instead of loading it",
                                    "drop `install` (deprecated) and use `docker buildx build --load`"))
        value = _scalar(inputs.get(ACTION_IMAGES[action])) or ""
        if action == "docker/setup-buildx-action":
            unknown = sorted(set(inputs) - SETUP_BUILDX_INPUTS)
            for key in unknown:
                findings.append(Finding(file, line, f"`{action}` in {where} has the input `{key}`, which this guard "
                                                    "does not read" + (", and its nodes pass driver options of their "
                                                                       "own, which may name the BuildKit image"
                                                                       if key == "append" else ""),
                                        "drop it, or teach rust/ci/workflow_pins.py SETUP_BUILDX_INPUTS what it does"))
            # The action passes each non-empty line, trimmed, as one
            # --driver-opt (getInputList with ignoreComma and quote off), so
            # buildx reads each line as the command's own option is read.
            unread, images = _driver_images([(option.strip(), option.strip())
                                             for option in re.split(r"\r?\n", value) if option.strip()])
            if unread is not None:
                findings.append(Finding(file, line, f"`{action}` in {where} passes a driver option this guard cannot "
                                                    f"read (`{unread}`), which may name the BuildKit image it starts",
                                        "give one line `image=<repository>:<tag>@sha256:<digest>`, literally"))
                continue
            if unknown:
                continue
        else:
            images = [value.strip()] if value.strip() else []
        if not images:
            findings.append(Finding(file, line, f"`{action}` in {where} starts the image its own default "
                                                "names, which a tag chooses",
                                    f"name the image in its `{ACTION_IMAGES[action]}` input by tag and digest"
                                    + (" (`image=<repository>:<tag>@sha256:<digest>`), or set `driver: docker`"
                                       if action == "docker/setup-buildx-action" else "")))
        for image in images:
            findings.extend(_image_finding(file, line, f"the image `{action}` starts in {where}", image))
    return findings


def _build_push_refusals(inputs: dict, where: str, root: Path) -> list[tuple[str, str]]:
    name = f"`docker/build-push-action` in {where}"
    refusals = [(f"{name} has the input `{key}`, which this guard does not read",
                 "drop it, or teach rust/ci/workflow_pins.py BUILD_PUSH_INPUTS what it does")
                for key in sorted(set(inputs) - BUILD_PUSH_INPUTS)]
    if "build-contexts" in inputs:
        refusals.append((f"{name} sets `build-contexts`, which can name other images or sources for the build",
                         "build from the one context"))
    sbom = (_scalar(inputs.get("sbom")) or "").strip().lower() if "sbom" in inputs else "false"
    attests = (_scalar(inputs.get("attests")) or "").lower() if "attests" in inputs else ""
    if sbom not in ("false", "") or "sbom" in attests:
        refusals.append((f"{name} {SBOM}", "drop `sbom:` and any `type=sbom` attestation"))
    context = (_scalar(inputs.get("context")) or "").strip()
    if not context:
        return refusals + [(f"{name} names no context, so it builds from the Git context of the commit, which "
                            "this guard does not read", "set `context:` to a directory of the checkout")]
    if REMOTE_CONTEXT.search(context):
        return refusals + [(f"{name} builds from a remote context `{context}`", "build from the checkout")]
    context_path = checkout_path(context, "${{" in context)
    file = (_scalar(inputs.get("file")) or "").strip()
    dockerfile = checkout_path(file, "${{" in file) if file else (
        None if context_path is None else posixpath.join(context_path, "Dockerfile"))
    if dockerfile is None or context_path is None:
        return refusals + [(f"{name} names its context or Dockerfile by something this guard cannot read",
                            "name both literally, as paths of the checkout")]
    arguments = {}
    for entry in re.split(r"\r?\n", _scalar(inputs.get("build-args")) or ""):
        key, equals, value = entry.strip().partition("=")
        if key:
            arguments[key] = value if equals and "${{" not in value and "$" not in value else None
    return refusals + build_refusals(dockerfile, arguments, name, root)


# Docker commands in run: scripts.

RUN_VALUES = {"-e", "--env", "--env-file", "-v", "--volume", "--mount", "--name", "--network", "--net", "-u", "--user",
              "--entrypoint", "-p", "--publish", "-w", "--workdir", "-m", "--memory", "--memory-swap", "--cpus",
              "--cap-drop", "--cap-add", "--platform", "--tmpfs", "-l", "--label", "--add-host", "-h", "--hostname",
              "--restart", "--shm-size", "--ulimit", "--security-opt", "--pull", "--stop-timeout", "--pids-limit",
              "--group-add", "--cidfile", "--expose", "--stop-signal", "--log-driver", "--log-opt", "--ipc"}
RUN_FLAGS = {"--rm", "-d", "--detach", "-i", "--interactive", "-t", "--tty", "-it", "-ti", "--init", "--read-only",
             "-q", "--quiet", "--no-healthcheck", "-P", "--publish-all"}
BUILD_VALUES = {"-t", "--tag", "-f", "--file", "--build-arg", "--progress", "--platform", "--target", "--label",
                "--iidfile", "--metadata-file", "--provenance", "--sbom", "--network", "--secret", "-o", "--output"}
BUILD_FLAGS = {"--pull", "--no-cache", "-q", "--quiet", "--load", "--rm", "--force-rm"}
COMPOSE_VALUES = {"-p", "--project-name", "-f", "--file", "--env-file", "--profile", "--project-directory",
                  "--progress", "--ansi", "--parallel"}
COMPOSE_FLAGS = {"--dry-run", "--compatibility"}
# Compose subcommands that create or pull nothing (`start` and `restart` run
# containers that already exist).
COMPOSE_READ_ONLY = {"down", "logs", "config", "ps", "exec", "stop", "rm", "kill", "ls", "top", "port", "images",
                     "version", "events", "cp", "pause", "unpause", "wait", "attach", "stats", "start", "restart"}
IMAGETOOLS_VALUES = {"-t", "--tag", "--format", "--annotation", "--prefer-index", "--builder"}
IMAGETOOLS_FLAGS = {"--raw", "--append", "--dry-run"}
BUILDX_READ_ONLY = {"version", "ls", "inspect", "use", "rm", "stop", "du", "prune"}
IMAGE_READ_ONLY = {"ls", "inspect", "rm", "prune", "tag", "history"}


SEVERAL_WORDS = ("is a word the shell may split or expand (an unquoted variable or substitution, a glob, a brace or "
                 "tilde expansion, a PowerShell splat), so it may become several words, options among them, where "
                 "docker reads its options")
SEVERAL_WORDS_FIX = "quote it, or write it literally"


def _unread(word: Word) -> Word:
    """A word the shell rewrites (expands) is no more readable than a
    variable: the docker readers take it as dynamic, and as split unless
    its one rewrite is a leading tilde."""
    return Word(word.text, True, word.quoted, word.split or not word.whole, True, word.whole) \
        if word.expands else word


def _options(arguments: list[Word], values: set, flags: set, command: str, interspersed: bool = True):
    """(positional words, {option: [values]}) or (reason, fix) for an option
    this guard does not read; without ``interspersed`` the first positional
    word ends the options (`docker run <image> <its own arguments>`)."""
    positional, options, index = [], {}, 0
    while index < len(arguments):
        word = arguments[index]
        text = word.text
        if positional and not interspersed:
            positional.extend(arguments[index:])
            break
        # An expression where the image or context stands is refused by its
        # reader, which names it.
        if word.split and not ("${{" in text and not text.startswith("-")):
            return (f"`{command} ... {text}`: `{text}` {SEVERAL_WORDS}", SEVERAL_WORDS_FIX)
        if text == "--":
            positional.extend(arguments[index + 1:])
            break
        if text.startswith("-") and len(text) > 1 and not word.quoted:
            name, equals, value = text.partition("=")
            if name in values:
                if equals:
                    options.setdefault(name, []).append(Word(value, word.dynamic, word.quoted))
                    index += 1
                elif index + 1 < len(arguments):
                    if arguments[index + 1].split:
                        return (f"`{command} {name} {arguments[index + 1].text}`: `{arguments[index + 1].text}` "
                                f"{SEVERAL_WORDS}", SEVERAL_WORDS_FIX)
                    options.setdefault(name, []).append(arguments[index + 1])
                    index += 2
                else:
                    return (f"`{command} {name}` has no value", "give the option its value")
                continue
            if text in flags:
                index += 1
                continue
            return (f"`{command} {text}` is an option this guard does not read, and an option can change which "
                    "image runs or where it comes from",
                    "drop it, or teach rust/ci/workflow_pins.py which of its option tables it belongs in")
        positional.append(word)
        index += 1
    return positional, options


def _image_word(word: Word, read: _Read, line: int) -> str | None:
    """The image a word names: its text, or the literal a plain variable was
    assigned once before this line; None when this guard cannot tell."""
    if not word.dynamic or OWN_IMAGE.fullmatch(word.text):
        return word.text
    match = re.fullmatch(r"\$\{?([A-Za-z_]\w*)\}?", word.text)
    if not match:
        return None
    other, _ = _other_use(read.text, match[1], read.dialect)
    writes = [entry for entry in read.variables if entry[1] == match[1]]
    if other or len(writes) != 1 or writes[0][2] is None or writes[0][0] >= line:
        return None
    return writes[0][2]


def _driver_images(options: list[tuple[str, str | None]]) -> tuple[str | None, list[str]]:
    """The images buildx driver options name, each option read as buildx
    reads one (a CSV record of key=value fields, csvToMap), from (shown
    text, text read or None) pairs: the first option this guard cannot
    read, or one of two image= fields, and the images named."""
    images = []
    for shown, read_text in options:
        fields = None if read_text is None else _csv_fields(read_text)
        if fields is None:
            return shown, images
        images += [field.split("=", 1)[1] for field in fields if field.startswith("image=")]
    return (", ".join(images) if len(images) > 1 else None), images


def _literal_word(word: Word, read: _Read, line: int) -> str | None:
    """The text docker receives for a word it reads as fields (a --mount, a
    --driver-opt) or a tag: the word's own text, or the value a plain bash
    variable was assigned once before this line from a word the shell passes
    as written; None when this guard cannot tell. This repository's own image
    names are not accepted unresolved here, as they are as images."""
    if not word.dynamic:
        return word.text
    match = re.fullmatch(r"\$\{?([A-Za-z_]\w*)\}?", word.text)
    if not match:
        return None
    other, _ = _other_use(read.text, match[1], read.dialect)
    writes = [entry for entry in read.variables if entry[1] == match[1]]
    if other or len(writes) != 1 or writes[0][2] is None or not writes[0][3] or writes[0][0] >= line:
        return None
    return writes[0][2]


def _docker_path(word: Word, directory: str, read: _Read, what: str) -> str | tuple[str, str] | None:
    """The checkout path a docker or compose path word names, as pip's
    `-r` is read: a `$GITHUB_WORKSPACE/` path anywhere, a relative one only
    before any directory change and under a literal working directory;
    (reason, fix) when it is relative to a directory this guard cannot
    place; None when it names no path of the checkout."""
    text = word.text.replace("\\", "/")
    if word.dynamic or "$" in text:
        return checkout_path(word.text, word.dynamic, ".")
    if read.moved:
        return (f"{what} `{word.text}` follows a directory change this guard does not follow",
                "name it under $GITHUB_WORKSPACE/, or set the step's working-directory instead of changing directory")
    if "$" in directory or EXPRESSION_MARK in directory:
        return (f"the step's working-directory {directory!r} is an expression, so {what} `{word.text}` cannot be "
                "found", "give the step a literal working-directory, or name the path under $GITHUB_WORKSPACE/")
    return checkout_path(word.text, False, directory)


def _docker_images(program: str, rest: list[Word], line: int, directory: str, root: Path, read: _Read):
    """Record what a docker command builds and which images it starts, for
    check_script to judge in step order; refuse what it cannot read."""
    def refuse(reason: str, fix: str = REFRESH):
        read.findings.append((line, reason, fix))

    def starts(word: Word, where: str, kind: str = "uses"):
        if "${{" in word.text or EXPRESSION_MARK in word.text:
            refuse(f"{where} `{word.text}`: a ${{{{ }}}} expression names it, so this guard cannot tell what runs")
            return
        ref = _image_word(word, read, line)
        if ref is None:
            refuse(f"{where} `{word.text}` is named by something this guard cannot resolve",
                   "name the image literally, or through a bash variable assigned once from a literal")
        else:
            read.images.append((line, kind, ref, where))

    rest = [_unread(word) for word in rest]
    sub = program.split(" ", 1)[1]
    loads = True  # a plain `docker build` loads what it builds; `buildx build` only with --load
    if sub == "image":
        if not rest or rest[0].dynamic:
            refuse("`docker image` with a subcommand this guard cannot read", "name the subcommand literally")
            return
        if rest[0].text == "pull":
            read.fetches.append((len(read.commands) - 1, line, "docker pull", rest[1:], "`docker image pull` fetches an image"))
            return
        if rest[0].text == "build":
            sub, rest = "build", rest[1:]
        elif rest[0].text in ("rm", "remove", "prune", "tag"):
            _image_changes(rest[0].text, rest[1:], line, read)
            return
        elif rest[0].text in IMAGE_READ_ONLY:
            return
        else:
            refuse(f"`docker image {rest[0].text}` is not a subcommand this guard reads",
                   f"use one of build, pull, {', '.join(sorted(IMAGE_READ_ONLY))}")
            return
    if sub == "buildx":
        if not rest or rest[0].dynamic:
            refuse("`docker buildx` with a subcommand this guard cannot read", "name the subcommand literally")
            return
        name, rest = rest[0].text, rest[1:]
        if name == "build":
            sub, loads = "build", False
        elif name == "imagetools":
            if not rest or rest[0].dynamic or rest[0].text not in ("create", "inspect"):
                refuse("`docker buildx imagetools` with a subcommand this guard does not read", "use create or inspect")
                return
            if rest[0].text == "inspect":
                return  # reads an image's metadata and starts nothing
            parsed = _options(rest[1:], IMAGETOOLS_VALUES, IMAGETOOLS_FLAGS, "docker buildx imagetools create")
            if isinstance(parsed, tuple) and isinstance(parsed[0], str):
                refuse(*parsed)
                return
            positional, _ = parsed
            if not positional:
                refuse("`docker buildx imagetools create` names no source image", "name the source image")
            # imagetools reads its sources from a registry, never from the
            # engine's images, so a tag an earlier step built is fetched too.
            for word in positional:  # the sources; -t names where the copy goes
                starts(word, "`docker buildx imagetools create` copies", "reads")
            return
        elif name == "create":
            parsed = _options(rest, {"--driver", "--driver-opt", "--name", "--buildkitd-flags", "--platform",
                                     "--config", "--node"}, {"--use", "--bootstrap", "--append", "--leave"},
                              "docker buildx create")
            if isinstance(parsed, tuple) and isinstance(parsed[0], str):
                refuse(*parsed)
                return
            _, options = parsed
            if [word.text for word in options.get("--driver", [])] == ["docker"]:
                return
            # buildx reads each --driver-opt as one CSV record of key=value
            # fields (csvToMap); a word this guard cannot read (a variable is
            # read only as the literal it was assigned once, _literal_word), a
            # record Go's CSV refuses or a second image= could name another
            # image.
            unread, images = _driver_images(
                [(word.text, _literal_word(word, read, line)) for word in options.get("--driver-opt", [])])
            if unread is not None:
                refuse(f"`docker buildx create` passes a --driver-opt this guard cannot read (`{unread}`), which "
                       "may name the BuildKit image it starts",
                       "pass one --driver-opt image=<repository>:<tag>@sha256:<digest>, literally or through a "
                       "bash variable assigned once from a literal")
                return
            if not images:
                refuse("`docker buildx create` starts buildx's default BuildKit image, which a tag chooses",
                       "pass --driver-opt image=<repository>:<tag>@sha256:<digest>")
            # The docker-container driver pulls its image first and falls back
            # to a local one only when the pull fails (buildx v0.39.1,
            # driver/docker-container/driver.go), so a build does not stand in.
            for image in images:
                read.images.append((line, "reads", image, "the BuildKit image `docker buildx create` starts"))
            return
        elif name in BUILDX_READ_ONLY:
            return
        else:
            refuse(f"`docker buildx {name}` is not a subcommand this guard reads",
                   f"use build, imagetools, create or {', '.join(sorted(BUILDX_READ_ONLY))}")
            return
    if sub == "build":
        refused = len(read.findings)
        parsed = _options(rest, BUILD_VALUES, BUILD_FLAGS, "docker build")
        if isinstance(parsed, tuple) and isinstance(parsed[0], str):
            refuse(*parsed)
            return
        positional, options = parsed
        files = options.get("-f", []) + options.get("--file", [])
        if len(positional) != 1:
            refuse("`docker build` names no build context" if not positional
                   else "`docker build` names more than one build context", "name one context directory")
            return
        context = positional[0]
        if context.text == "-" or [word.text for word in files] == ["-"]:
            refuse("`docker build` reads its Dockerfile from standard input, which this guard cannot read",
                   "build from a Dockerfile of the checkout with -f")
            return
        if REMOTE_CONTEXT.search(context.text):
            refuse(f"`docker build` builds from a remote context `{context.text}`", "build from the checkout")
            return
        if len(files) > 1:
            refuse("`docker build` names more than one Dockerfile", "name one with -f")
            return
        for word in options.get("--sbom", []):
            if word.text.lower() != "false":
                refuse(f"`docker build --sbom={word.text}` {SBOM}", "drop --sbom")
        placed = _docker_path(files[0] if files else context, directory, read,
                              "`docker build -f`" if files else "`docker build`'s context")
        if isinstance(placed, tuple):
            refuse(*placed)
            return
        if files:
            dockerfile = placed
        else:
            dockerfile = None if placed is None else posixpath.join(placed, "Dockerfile")
        if dockerfile is None:
            refuse(f"`docker build` names its Dockerfile by a path this guard cannot read "
                   f"(`{files[0].text if files else context.text}`)",
                   "name it literally, or under $GITHUB_WORKSPACE/")
            return
        arguments = {}
        for word in options.get("--build-arg", []):
            name, equals, value = word.text.partition("=")
            # A dynamic name shows as `$...` in its text, and build_refusals
            # refuses a name it cannot read.
            arguments[name] = value if equals and not word.dynamic else None
        for reason, fix in build_refusals(dockerfile, arguments, "`docker build`", root):
            refuse(reason, fix)
        outputs = options.get("-o", []) + options.get("--output", [])
        load_flag = any(word.text == "--load" for word in rest)
        tags = options.get("-t", []) + options.get("--tag", [])
        # A plain `docker build` runs on the engine's default builder, which
        # loads what it builds; BUILDX_BUILDER, which could name another, is
        # refused wherever it is set (check_docker_settings).
        loads = (loads or load_flag) and not outputs
        for word in tags:
            tag = _literal_word(word, read, line)
            if tag is None:
                refuse(f"`docker build -t {word.text}` tags an image by a name this guard cannot read",
                       "name the tag literally, or through a bash variable assigned once from a literal")
            elif loads and len(read.findings) == refused:
                read.images.append((line, "built" if read.crediting else "built-unseen", tag, "docker build"))
        return
    if sub == "run":
        parsed = _options(rest, RUN_VALUES, RUN_FLAGS, f"docker {sub}", interspersed=False)
        if isinstance(parsed, tuple) and isinstance(parsed[0], str):
            refuse(*parsed)
            return
        positional, options = parsed
        if not positional:
            refuse(f"`docker {sub}` names no image", "name the image")
            return
        for word in options.get("--mount", []):
            # A variable assigned once from a literal is read as that literal
            # (_literal_word).
            mount = _literal_word(word, read, line)
            fields = None if mount is None else _csv_fields(mount)
            if fields is None:
                refuse(f"`docker run --mount {word.text}` is a --mount this guard cannot read, and a mount can name "
                       "an image", "write the mount literally, or through a bash variable assigned once from a literal")
                return
            if any(key.strip().lower() == "type" and value.strip().lower() == "image"
                   for key, _, value in (field.partition("=") for field in fields)):
                refuse(f"`docker run --mount {mount}` mounts an image's files, which this guard does not read "
                       "as an image it starts", "copy the files in a build, or mount a directory instead")
                return
        # `--pull always` fetches the name from a registry even when a step
        # built it, and so may `--platform`, when the image built is for
        # another platform, unless `--pull never` forbids any fetch.
        policies = [word.text for word in options.get("--pull", [])]
        never = bool(policies) and all(policy == "never" for policy in policies)
        pulls = any(policy not in ("never", "missing") for policy in policies) \
            or ("--platform" in options and not never)
        starts(positional[0], f"`docker {sub}` starts", "pulls" if pulls else "uses")
        return
    if sub == "compose":
        _compose_images(rest, line, directory, root, read, refuse)
    if sub == "tag":
        _image_changes("tag", rest, line, read)


def _image_changes(action: str, arguments: list[Word], line: int, read: _Read):
    """Record a step that removes local images or points a tag at another
    image: an earlier build of that tag is no longer what the tag names."""
    words = [word for word in arguments if not word.text.startswith("-") or word.quoted]
    if action == "prune":
        # --all removes every image no container uses; a word this guard
        # cannot read may be --all.
        if any(word.dynamic or word.text in ("-a", "--all")
               or (word.text.startswith("--all=") and word.text.split("=", 1)[1].lower() not in ("false", "0"))
               or re.fullmatch(r"-[A-Za-z]*a[A-Za-z]*", word.text) for word in arguments):
            read.images.append((line, "removed-all", "", "docker image prune --all"))
        return
    if action == "tag":
        if len(words) == 2 and not words[0].dynamic and not words[1].dynamic:
            read.images.append((line, "retag" if read.crediting else "retag-unseen", (words[0].text, words[1].text),
                                "docker tag"))
        else:
            read.images.append((line, "removed-all", "", "docker tag"))
        return
    for word in words:
        if word.dynamic:
            read.images.append((line, "removed-all", "", "docker image rm"))
        else:
            read.images.append((line, "removed", word.text, "docker image rm"))


# `pull_policy` values that use an image already present without fetching it.
COMPOSE_LOCAL_POLICIES = {None, "missing", "if_not_present", "never"}
# Compose subcommands that may create or pull a service's container, read here;
# any other subcommand outside COMPOSE_READ_ONLY is refused.
COMPOSE_STARTS = {"up", "run", "create", "pull", "build", "scale", "watch"}
# Options of those subcommands that take a value (`--pull`'s is read).
COMPOSE_OPTION_VALUES = {"-e", "--env", "--env-from-file", "--entrypoint", "--name", "-u", "--user", "-w",
                         "--workdir", "-v", "--volume", "-p", "--publish", "-l", "--label", "--pull", "--cap-add",
                         "--cap-drop", "-t", "--timeout", "--wait-timeout", "--scale", "--exit-code-from",
                         "--attach", "--no-attach", "--policy"}


class _ComposeLoader(yaml.SafeLoader):
    """Compose's YAML: `!reset` empties a key and `!override` replaces it
    when files are merged; a file judged on its own reads them as that."""


def _compose_value(loader, node):
    if isinstance(node, yaml.MappingNode):
        return loader.construct_mapping(node, deep=True)
    if isinstance(node, yaml.SequenceNode):
        return loader.construct_sequence(node, deep=True)
    return loader.construct_scalar(node)


_ComposeLoader.add_constructor("!reset", lambda loader, node: None)
_ComposeLoader.add_constructor("!override", _compose_value)


def _compose_unread(words: list[Word]) -> str | None:
    """The first word of a compose subcommand's options this guard cannot
    read (a variable, "$@", an expression): any of them may be `--pull
    always`, or the value of an option that is."""
    return next((word.text for word in words if word.dynamic), None)


COMPOSE_UNREAD = ("is a word this guard cannot read where compose reads its own options and subcommand, so it may "
                  "name another compose file or subcommand")


def _compose_images(rest: list[Word], line: int, directory: str, root: Path, read: _Read, refuse):
    files, index, project = [], 0, None
    while index < len(rest):
        word, text = rest[index], rest[index].text
        name, equals, value = text.partition("=")
        if word.dynamic and not (text.startswith("-") and equals and "$" not in name and "${{" not in name
                                 and name in COMPOSE_VALUES and not word.split):
            refuse(f"`docker compose ... {text}`: `{text}` {COMPOSE_UNREAD}",
                   "write compose's options and subcommand literally")
            return
        if not text.startswith("-") or word.quoted:
            break
        if name in COMPOSE_VALUES:
            given = Word(value, word.dynamic, word.quoted, word.split) if equals \
                else (rest[index + 1] if index + 1 < len(rest) else None)
            if given is None:
                refuse(f"`docker compose {name}` has no value", "give the option its value")
                return
            if given.split:
                refuse(f"`docker compose {name} {given.text}`: `{given.text}` {COMPOSE_UNREAD}",
                       "quote the value, or write it literally")
                return
            if name in ("-f", "--file"):
                files.append(given)
            elif name == "--project-directory":
                project = given
            index += 1 if equals else 2
        elif text in COMPOSE_FLAGS:
            index += 1
        else:
            refuse(f"`docker compose {text}` before the subcommand is an option this guard does not read",
                   "drop it, or teach rust/ci/workflow_pins.py COMPOSE_VALUES or COMPOSE_FLAGS")
            return
    subcommand = rest[index] if index < len(rest) else None
    if subcommand is None:
        return  # compose prints its help
    tail = rest[index + 1:]
    action = subcommand.text  # a subcommand this guard cannot read was refused above
    if action == "down":
        # `down --rmi` removes the services' images, so a tag a step built is
        # gone; a word this guard cannot read may be --rmi.
        if any(word.dynamic or word.text == "--rmi" or word.text.startswith("--rmi=") for word in tail):
            read.images.append((line, "removed-all", "", "docker compose down --rmi"))
        return
    if action in COMPOSE_READ_ONLY:
        return
    if action is not None and action not in COMPOSE_STARTS:
        refuse(f"`docker compose {action}` is not a subcommand this guard reads",
               f"use one of {', '.join(sorted(COMPOSE_STARTS | COMPOSE_READ_ONLY))}, or teach "
               "rust/ci/workflow_pins.py COMPOSE_STARTS or COMPOSE_READ_ONLY what it does")
        return
    if not files:
        refuse("`docker compose` that may start or pull images reads a compose file it does not name",
               "name the compose file with -f")
        return
    if action == "run":
        # `run` passes everything after the service to the container: compose's
        # own options are the ones before it, with their values.
        own, position = [], 0
        while position < len(tail):
            word = tail[position]
            if word.dynamic:
                own.append(word)  # an option or the service: this guard cannot tell which
                break
            if not word.text.startswith("-") or word.quoted:
                break
            own.append(word)
            if "=" not in word.text and word.text in COMPOSE_OPTION_VALUES and position + 1 < len(tail):
                own.append(tail[position + 1])
                position += 2
                continue
            position += 1
        tail = own
    # An option of the subcommand that this guard cannot read may pull every
    # service: each is judged as pulled.
    unread = None if action == "build" else _compose_unread(tail)
    after = [word.text for word in tail]
    # `--pull` on `up`, `run` or `create`: `always` (or a duration) fetches
    # every service's image; `never` and `build` fetch none; `missing`, the
    # default, fetches one that is not present.
    policy_flag = next((value.split("=", 1)[1] if "=" in value else (after[number + 1] if number + 1 < len(after) else "")
                        for number, value in enumerate(after) if value == "--pull" or value.startswith("--pull=")),
                       None)
    pulls_all = action not in ("pull", "build") and policy_flag not in (None, "never", "missing", "build")
    # A buildable service is shown not to be pulled only by `pull_policy:
    # build` or `never`, `--build`, `--pull never|build`, or the `build`
    # subcommand; `compose pull --ignore-buildable` skips only buildable ones.
    # Compose resolves every file's relative paths from the project directory:
    # --project-directory, else the first file's directory.
    base = None
    if project is not None:
        placed = _docker_path(project, directory, read, "`docker compose --project-directory`")
        if isinstance(placed, tuple):
            refuse(*placed)
            return
        base = placed
    else:
        placed = _docker_path(files[0], directory, read, "`docker compose -f`")
        base = None if not isinstance(placed, str) else posixpath.dirname(placed)
    for word in files:
        relative = _docker_path(word, directory, read, "`docker compose -f`")
        if isinstance(relative, tuple):
            refuse(*relative)
            continue
        if relative is None:
            refuse(f"`docker compose -f {word.text}` names a compose file by a path this guard cannot read",
                   "name it literally, or under $GITHUB_WORKSPACE/")
            continue
        path = root / relative
        if not path.is_file():
            refuse(f"`docker compose -f {word.text}` names a file the checkout does not have",
                   "name a compose file of the checkout")
            continue
        compose_text, unreadable = read_checkout_text(path, word.text)
        if unreadable:
            refuse(*unreadable)
            continue
        try:
            document = yaml.load(compose_text, Loader=_ComposeLoader) or {}
        except (yaml.YAMLError, RecursionError) as error:
            refuse(f"`{word.text}` is not YAML this guard can read ({error})", "fix the compose file")
            continue
        if not isinstance(document, dict):
            refuse(f"{word.text} is not a mapping of compose keys this guard can read", "fix the compose file")
            continue
        if "include" in document:
            refuse(f"`include:` in {word.text} pulls in compose files this guard does not read",
                   "name each compose file with -f")
        services = document.get("services")
        if services is not None and not isinstance(services, dict):
            refuse(f"`services:` in {word.text} is not a mapping of services this guard can read",
                   "write `services:` as a mapping of service names")
            continue
        for service, body in (services or {}).items():
            body = body if isinstance(body, dict) else {}
            where = f"the service {service!r} in {word.text}"
            image = body.get("image")
            if "extends" in body:
                refuse(f"{where} uses `extends:`, which takes its settings from a service this guard does not "
                       "read here", "write the service's settings out in this file")
                continue
            build = body.get("build")
            policy = body.get("pull_policy")
            if policy is not None and not isinstance(policy, str):
                refuse(f"{where} has a `pull_policy` this guard cannot read", "write `pull_policy:` as one value")
                continue
            buildable = build is not None and build is not False  # `build: {}` is the default context
            if image is not None and not isinstance(image, str):
                refuse(f"{where} has an `image:` this guard cannot read (`{image!r}`)",
                       "write `image:` as a quoted string")
                continue
            if buildable:
                if base is None:
                    refuse(f"{where} builds from a context relative to a project directory this guard cannot read",
                           "name the first compose file, or --project-directory, literally")
                else:
                    for reason, fix in _compose_build(build, base, where, root):
                        refuse(reason, fix)
            if action == "build":
                continue  # `compose build` builds; it starts and pulls nothing
            # A `--pull` on the command overrides the file's pull_policy.
            effective = policy_flag if policy_flag is not None else policy
            if unread is not None:
                kind = ("may-pull", unread)
            elif action == "pull":
                if buildable and "--ignore-buildable" in after:
                    continue
                kind = "pulls"
            elif pulls_all or effective not in COMPOSE_LOCAL_POLICIES | {"build"}:
                kind = "pulls"
            elif buildable and ("--build" in after or effective in ("build", "never")):
                continue
            elif body.get("platform") is not None and effective != "never":
                kind = "pulls"  # compose fetches the image when the one present is for another platform
            else:
                kind = "uses"
            if image is None:
                if buildable:
                    continue  # compose names the image it builds after the project and service
                refuse(f"{where} names no image this guard can read",
                       "give it `image: <repository>:<tag>@sha256:<digest>` or a `build:`")
                continue
            read.images.append((line, kind, image, where))


def _compose_build(build, base: str, where: str, root: Path) -> list[tuple[str, str]]:
    """The refusals of one compose service's `build:` (a context string or a
    mapping), relative to the project directory ``base``."""
    if isinstance(build, str):
        build = {"context": build}
    if not isinstance(build, dict):
        return [(f"{where} has a `build:` this guard cannot read", "write `build:` as a context or a mapping")]
    refusals = []
    for key in sorted(set(build) - COMPOSE_BUILD_KEYS, key=str):
        if key in ("dockerfile_inline", "additional_contexts"):
            refusals.append((f"{where} sets `build.{key}`, which builds from something other than a Dockerfile of "
                             "the checkout", "build from a Dockerfile of the checkout"))
        else:
            refusals.append((f"{where} sets `build.{key}`, which this guard does not read (`cache_from` can "
                             "supply a build's layers from a registry)",
                             "drop it, or teach rust/ci/workflow_pins.py COMPOSE_BUILD_KEYS what it does"))
    context = str(build.get("context", "."))
    if REMOTE_CONTEXT.search(context):
        return refusals + [(f"{where} builds from a remote context `{context}`", "build from the checkout")]
    context_path = checkout_path(context, False, base)
    dockerfile = str(build.get("dockerfile", "Dockerfile"))
    if context_path is None or "$" in context or "$" in dockerfile:
        return refusals + [(f"{where} names its build context or Dockerfile by something this guard cannot read",
                            "name both literally")]
    if "dockerfile_inline" in build:
        return refusals
    arguments = build.get("args") or {}
    if isinstance(arguments, list) and not all(isinstance(entry, str) for entry in arguments):
        return refusals + [(f"{where} has a build argument this guard cannot read "
                            f"(`{next(entry for entry in arguments if not isinstance(entry, str))}`)",
                            "write each build argument as NAME=value")]
    if isinstance(arguments, list):
        arguments = dict(entry.partition("=")[::2] if "=" in str(entry) else (str(entry), None)
                         for entry in arguments)
    read = {str(key): (None if value is None or "$" in str(value) else str(value))
            for key, value in (arguments.items() if isinstance(arguments, dict) else [])}  # names: build_refusals
    return refusals + build_refusals(posixpath.normpath(posixpath.join(context_path, dockerfile)), read, where, root)


def check_workflow(path: Path, root: Path = ROOT, used: set | None = None) -> list[Finding]:
    file = path.relative_to(root).as_posix() if path.is_relative_to(root) else path.name
    text, unreadable = read_checkout_text(path, file)
    if unreadable:
        return [Finding(file, 1, *unreadable)]
    try:
        yaml.compose(text, Loader=yaml.SafeLoader)
    except (yaml.YAMLError, RecursionError) as error:
        return [Finding(file, 1, f"{file} is not YAML this guard can read ({error})", "fix the workflow")]
    source_lines = text.splitlines()  # line numbers for findings only
    environment: list = []
    uses, scripts = workflow_parts(text, environment)
    findings = check_environment(environment, file)
    for key in merge_keys(yaml.compose(text, Loader=yaml.SafeLoader)):
        findings.append(Finding(file, key.start_mark.line + 1, "a YAML merge key (<<) adds keys this guard, which "
                                                               "reads the composed tree, does not apply",
                                "write the keys out, or share whole steps through an anchor and alias"))
    seen: set = set()
    for item in uses:
        if item.value.strip().startswith("./"):
            findings.extend(check_local_action(item, file, root, seen))
        else:
            findings.extend(check_uses(item, source_lines, file))
    findings.extend(check_workflow_images(text, file, root))
    installs: dict[str, list[PipInstall]] = {}
    built: dict[str, set] = {}
    for script in scripts:
        findings.extend(check_script(script, source_lines, file, root, installs.setdefault(script.job, []), used,
                                     built.setdefault(script.job, set())))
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
    findings += check_dockerfiles(root)
    for stale in sorted(REPLACEMENTS - used, key=str):
        findings.append(Finding("rust/ci/workflow_pins.py", 1,
                                f"REPLACEMENTS allows {stale.gap_file} {stale.package} {stale.gap_version} over "
                                f"{stale.hashed_file} {stale.hashed_version} in {stale.workflow} job {stale.job!r}, "
                                "which no install needs any more",
                                "remove that entry from REPLACEMENTS"))
    for key in sorted(set(FETCHES) - used):
        findings.append(Finding("rust/ci/workflow_pins.py", 1,
                                f"FETCHES lists {key[3]!r} in {key[0]} job {key[1]!r}, step {key[2]!r}, which no "
                                "command there runs any more", "remove that entry from FETCHES"))
    for key in sorted(set(VARIABLE_COMMANDS) - used):
        findings.append(Finding("rust/ci/workflow_pins.py", 1,
                                f"VARIABLE_COMMANDS lists {key[3]} in {key[0]} job {key[1]!r}, step {key[2]!r}, "
                                "which no command there runs any more", "remove that entry from VARIABLE_COMMANDS"))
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

    def image_digest(self, name: str, tag: str) -> tuple[str, str]:
        """(digest, media type) of what ``name:tag`` names now, read by an
        anonymous HEAD (``registry_digest``)."""
        return registry_digest(name, tag)


# Multi-platform images are pinned by their index (manifest list) digest, so
# every platform a build or a job runs on resolves to the image the pin names.
INDEX_TYPES = frozenset({"application/vnd.oci.image.index.v1+json",
                         "application/vnd.docker.distribution.manifest.list.v2+json"})
MANIFEST_ACCEPT = ", ".join([*sorted(INDEX_TYPES), "application/vnd.oci.image.manifest.v1+json",
                             "application/vnd.docker.distribution.manifest.v2+json"])
# The guard's own tests name synthetic pins; they are not pins to refresh.
IMAGE_PIN_EXEMPT = frozenset({"tests/test_workflow_pins.py", "tests/test_image_supply_chain_pins.py"})
# A pin starts where no name, path or registry character precedes it, or
# right after a `docker://` or `docker-image://` transport.
IMAGE_PIN = re.compile(r"(?:(?<![\w./:@-])|(?<=docker://)|(?<=docker-image://))" + PINNED_IMAGE.pattern
                       + r"(?![0-9a-f])")


def manifest_url(name: str, tag: str) -> str:
    """The registry API URL of ``name:tag``'s manifest."""
    first, _, rest = name.partition("/")
    if rest and ("." in first or ":" in first or first == "localhost"):
        host, repository = first, rest
    else:
        host, repository = "docker.io", name
    if host == "docker.io":
        host = "registry-1.docker.io"
        repository = repository if "/" in repository else f"library/{repository}"
    return f"https://{host}/v2/{repository}/manifests/{urllib.parse.quote(tag, safe='')}"


def _bearer_challenge(header: str) -> dict[str, str]:
    scheme, _, rest = header.partition(" ")
    if scheme.lower() != "bearer":
        raise RuntimeError(f"the registry asks for {scheme!r} authentication, not an anonymous bearer token")
    return dict(re.findall(r'(\w+)="([^"]*)"', rest))


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Follow no redirect: urllib turns a redirected HEAD into a GET, which a
    registry counts as a pull, and would send the token on to another host."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def _registry_open(request: urllib.request.Request, timeout: float = 30):
    return urllib.request.build_opener(_NoRedirect).open(request, timeout=timeout)


def _registry_head(url: str, token: str | None) -> tuple[dict, int]:
    headers = {"Accept": MANIFEST_ACCEPT, "User-Agent": "workflow-pins"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(url, headers=headers, method="HEAD")
    try:
        with _registry_open(request, timeout=30) as response:
            return dict(response.headers.items()), 200
    except urllib.error.HTTPError as error:
        if 300 <= error.code < 400:
            raise RuntimeError(f"{url} answered with a redirect ({error.code}), which this tool does not follow, "
                               "because a followed redirect asks by GET, which counts as a pull") from None
        if error.code != 401:
            raise
        return {key.lower(): value for key, value in error.headers.items()}, 401


def registry_digest(name: str, tag: str) -> tuple[str, str]:
    """(digest hex, media type) of what ``name:tag`` names now, by a HEAD
    request with an anonymous token (fetched by GET from the registry's
    token service): a HEAD is not a pull (Docker Hub does not count it
    against the pull limit), and no credential is ever sent."""
    url = manifest_url(name, tag)
    headers, status = _registry_head(url, None)
    if status == 401:
        challenge = _bearer_challenge(headers.get("www-authenticate", ""))
        realm = challenge.pop("realm", "")
        if urllib.parse.urlsplit(realm).scheme != "https":
            raise RuntimeError(f"{name}:{tag}: the registry's token realm {realm!r} is not https")
        query = urllib.parse.urlencode({key: value for key, value in challenge.items() if key in ("service", "scope")})
        request = urllib.request.Request(f"{realm}?{query}", headers={"User-Agent": "workflow-pins"})
        with urllib.request.urlopen(request, timeout=30) as response:
            body = json.loads(response.read())
        token = body.get("token") or body.get("access_token")
        if not token:
            raise RuntimeError(f"{name}:{tag}: the registry gave no anonymous token")
        headers, status = _registry_head(url, token)
        if status != 200:
            raise RuntimeError(f"{name}:{tag}: the registry refused an anonymous read")
    lowered = {key.lower(): value for key, value in headers.items()}
    digest = lowered.get("docker-content-digest", "")
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise RuntimeError(f"{name}:{tag}: the registry gave no sha256 digest ({digest!r})")
    return digest.split(":", 1)[1], lowered.get("content-type", "").split(";")[0].strip()


@dataclass
class Staging:
    """New file texts and what changed, written only by ``commit``: every
    kind of pin a `write` moves is read and resolved before any file is."""
    texts: dict = field(default_factory=dict)  # resolved Path -> new text
    messages: list = field(default_factory=list)

    def read(self, path: Path) -> str:
        key = path.resolve()
        return self.texts[key] if key in self.texts else path.read_bytes().decode("utf-8")

    def stage(self, path: Path, text: str):
        self.texts[path.resolve()] = text

    def commit(self, out=sys.stdout):
        """Write every staged file, or none: each new text goes to a
        temporary file first, and a failure while replacing puts back every
        file already replaced and removes every temporary file."""
        temporaries, originals, replaced = [], {}, []
        try:
            for path, text in self.texts.items():
                originals[path] = path.read_bytes()
                temporary = path.with_name(path.name + ".workflow-pins.tmp")
                temporaries.append(temporary)
                temporary.write_bytes(text.encode("utf-8"))
            for (path, _), temporary in zip(self.texts.items(), temporaries):
                os.replace(temporary, path)
                replaced.append(path)
        except BaseException:
            for path in replaced:
                path.write_bytes(originals[path])
            for temporary in temporaries:
                temporary.unlink(missing_ok=True)
            raise
        for message in self.messages:
            print(message, file=out)


@dataclass
class ImagePin:
    file: str
    line: int
    name: str
    tag: str
    digest: str
    start: int  # character offsets of the whole reference in the file's text
    end: int

    @property
    def text(self) -> str:
        return f"{self.name}:{self.tag}@sha256:{self.digest}"


def _pin_candidates(root: Path) -> list[str]:
    import subprocess

    if (root / ".git").exists():
        try:
            done = subprocess.run(["git", "-C", str(root), "grep", "-lIzE", r"@sha256:[0-9a-f]{64}"],
                                  capture_output=True, timeout=60)
        except (OSError, subprocess.TimeoutExpired):
            done = None
        if done is not None and done.returncode in (0, 1):
            return sorted(name for name in done.stdout.decode("utf-8").split("\0") if name)
    return tracked_files(root)


def image_pins(root: Path = ROOT, staging: Staging | None = None) -> list[ImagePin]:
    """Every ``<repository>:<tag>@sha256:<64 hex>`` in the checkout's tracked
    text (as ``staging`` has it), but for the guard's own tests."""
    pins = []
    staging = staging or Staging()
    for file in _pin_candidates(root):
        if file in IMAGE_PIN_EXEMPT:
            continue
        try:
            text = staging.read(root / file)
        except (OSError, UnicodeDecodeError):
            continue
        for match in IMAGE_PIN.finditer(text):
            pins.append(ImagePin(file, text.count("\n", 0, match.start()) + 1, match["name"], match["tag"],
                                 match["digest"], match.start(), match.end()))
    return pins


HUB_SPELLING = re.compile(r"^(?:(?:docker\.io|index\.docker\.io|registry-1\.docker\.io|mirror\.gcr\.io)/)?"
                          r"(?:library/)?")


def hub_repository(name: str) -> str:
    """A repository as Docker Hub names it, whichever of its spellings
    (`docker.io/library/<name>` or `<name>`) the text uses."""
    return HUB_SPELLING.sub("", name, count=1)


def write_images(upstream: Upstream, targets: dict[str, str], refresh: bool, root: Path = ROOT,
                 out=sys.stdout, staging: Staging | None = None) -> int:
    """Rewrite image pins: every pin of a repository in ``targets`` (name ->
    new tag), or with ``refresh`` every pin, to the digest its tag names now.
    Every digest is read, and must be a multi-platform index, before any file
    is written; returns the number of references changed."""
    own = staging or Staging()
    found = image_pins(root, own)
    targets = {hub_repository(name): tag for name, tag in targets.items()}
    for name in targets:
        tags = sorted({pin.tag for pin in found if hub_repository(pin.name) == name})
        if not tags:
            raise RuntimeError(f"no pin of {name} in the checkout: write the first one by hand as "
                               f"{name}:<tag>@sha256:<index digest>")
        if len(tags) > 1:
            raise RuntimeError(f"{name} is pinned under more than one tag ({' and '.join(f'{name}:{tag}' for tag in tags)}), "
                               f"and --image would move all of them to one; edit the one to move by hand, then "
                               "`write --refresh-images`; nothing was written")
    resolved: dict[tuple[str, str], str] = {}
    changes = []
    for pin in found:
        if hub_repository(pin.name) in targets:
            tag = targets[hub_repository(pin.name)]
        elif refresh and not targets:
            tag = pin.tag
        else:
            continue
        if (pin.name, tag) not in resolved:
            digest, media = upstream.image_digest(pin.name, tag)
            if media not in INDEX_TYPES:
                raise RuntimeError(f"{pin.name}:{tag} names {media or 'an unknown type'}, not a multi-platform "
                                   "index, so its digest would pin one platform; nothing was written")
            resolved[(pin.name, tag)] = digest
        new = f"{pin.name}:{tag}@sha256:{resolved[(pin.name, tag)]}"
        if new != pin.text:
            changes.append((pin, new))
    by_file: dict[str, list] = {}
    for pin, new in changes:
        by_file.setdefault(pin.file, []).append((pin, new))
    writes = []
    for file, edits in by_file.items():
        text = own.read(root / file)
        for pin, new in sorted(edits, key=lambda edit: edit[0].start, reverse=True):
            if text[pin.start:pin.end] != pin.text:
                raise RuntimeError(f"{file} changed while the pins were read; nothing was written")
            text = text[:pin.start] + new + text[pin.end:]
        writes.append((root / file, text))
    # Every file is read and every digest resolved before any is written.
    for path, text in writes:
        own.stage(path, text)
    own.messages.extend(f"{pin.file}:{pin.line}: {pin.text} -> {new}" for pin, new in changes)
    if staging is None:
        own.commit(out)
    return len(changes)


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
    # Every lookup that fails is printed UNRESOLVED and counted, and the
    # report goes on: one upstream's failure must not hide the other pins.
    for pin in action_pins(root):
        key = (pin.repository, pin.ref)
        if key not in seen:
            try:
                seen[key] = (upstream.resolve(pin.repository, pin.ref), None)
            except Exception as error:
                seen[key] = (None, f"{type(error).__name__}: {error}")
        now, error = seen[key]
        state = f"UNRESOLVED ({error})" if now is None else ("same" if now == pin.sha else f"MOVED to {now}")
        moved += state != "same"
        print(f"action  {pin.file}:{pin.line}  {pin.action}  {pin.ref}  {pin.sha}  {state}", file=out)
    for path in hashed_files(root):
        file = path.relative_to(root).as_posix()
        for requirement in parse_requirements(path.read_text(encoding="utf-8")).requirements:
            try:
                files = upstream.hashes(requirement.name, requirement.version)
                latest = upstream.latest(requirement.name)
            except Exception as error:
                moved += 1
                print(f"package {file}:{requirement.line}  {requirement.name}=={requirement.version}  "
                      f"UNRESOLVED ({type(error).__name__}: {error})", file=out)
                continue
            hashes = "hashes same" if sorted(requirement.hashes) == files else "HASHES DIFFER from PyPI"
            newer = "" if latest == requirement.version else f"; PyPI's newest is {latest}"
            moved += hashes != "hashes same"
            print(f"package {file}:{requirement.line}  {requirement.name}=={requirement.version}  {hashes}{newer}",
                  file=out)
    digests = {}
    for pin in image_pins(root):
        key = (pin.name, pin.tag)
        if key not in digests:
            try:
                digests[key] = upstream.image_digest(*key)
            except Exception as error:  # one registry's failure must not hide the other pins
                digests[key] = (None, f"{type(error).__name__}: {error}")
        digest, media = digests[key]
        if digest is None:
            state = f"UNRESOLVED ({media})"
        elif media not in INDEX_TYPES:
            state = f"NOT A MULTI-PLATFORM INDEX ({media or 'unknown type'}): sha256:{digest}"
        elif digest == pin.digest:
            state = "same"
        else:
            state = f"MOVED to sha256:{digest}"
        moved += state != "same"
        print(f"image   {pin.file}:{pin.line}  {pin.name}:{pin.tag}  sha256:{pin.digest}  {state}", file=out)
    return 1 if moved else 0


def write_actions(upstream: Upstream, targets: dict[str, str], refresh: bool, root: Path = ROOT,
                  out=sys.stdout, staging: Staging | None = None) -> int:
    """Rewrite ``uses:`` pins: each action in ``targets`` (action or repo ->
    new ref), or with ``refresh`` every pin to what its comment resolves to."""
    own = staging or Staging()
    resolved, writes, messages = {}, [], []
    for path in workflow_files(root):
        text = own.read(path)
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
        own.stage(path, text)
    own.messages.extend(messages)
    if staging is None:
        own.commit(out)
    return sum(count for _, _, count in writes)


def write_requirements(upstream: Upstream, versions: dict[str, str], files: list[Path], root: Path = ROOT,
                       out=sys.stdout, staging: Staging | None = None) -> int:
    """Set ``versions`` (canonical name -> version) with fresh hashes in every
    hashed file that pins them, and rehash every requirement of ``files``.
    Every version and hash is read from PyPI before any file is written, so
    a failed lookup leaves every file as it was."""
    own = staging or Staging()
    targets = {path.resolve() for path in files}
    rewritten, notes = [], []
    for path in sorted(set(hashed_files(root)) | {path for path in files}):
        text = own.read(path)
        rehash = path.resolve() in targets

        def replace(requirement: Requirement):
            version = versions.get(requirement.key, requirement.version)
            if requirement.key not in versions and not rehash:
                return None
            hashes = upstream.hashes(requirement.name, version)
            if version == requirement.version and hashes == requirement.hashes:
                return None
            notes.append(f"{path.relative_to(root).as_posix()}:{requirement.line}: {requirement.name}=="
                         f"{requirement.version} -> {version} ({len(hashes)} hashes)")
            return Requirement(requirement.name, requirement.extras, version, requirement.marker, hashes,
                               requirement.line, requirement.start, requirement.end)

        new = rewrite_requirements(text, replace)
        if new != text:
            rewritten.append((path, new))
    for path, new in rewritten:
        own.stage(path, new)
    own.messages.extend(notes)
    if staging is None:
        own.commit(out)
    return len(rewritten)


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
    write.add_argument("--image", action="append", default=[], metavar="REPOSITORY:TAG",
                       help="move every pin of that repository to this tag, at the digest of the multi-platform "
                            "index the tag names now")
    write.add_argument("--refresh-images", action="store_true",
                       help="move each image pin to the digest its own tag names now (a tag that moved)")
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
        if name in targets:
            parser.error(f"--action names {name} twice; name each action once")
        targets[name] = ref
    versions = {}
    for value in args.requirement:
        name, separator, version = value.partition("==")
        if not separator or not name or not version:
            parser.error(f"--requirement {value!r} is not name==version")
        if canonical(name) in versions:
            parser.error(f"--requirement names {name} twice; name each package once")
        versions[canonical(name)] = version
    files = [path if path.is_absolute() else root / path for path in args.hash_file]
    images = {}
    for value in args.image:
        match = IMAGE_TARGET.fullmatch(value)
        if not match:
            parser.error(f"--image {value!r} is not repository:tag (the digest is what write looks up)")
        if hub_repository(match["name"]) in {hub_repository(name) for name in images}:
            parser.error(f"--image names {match['name']} twice; name each repository once")
        images[match["name"]] = match["tag"]
    if images and args.refresh_images:
        parser.error("--image and --refresh-images move different sets of pins; pass one")
    if not (targets or args.refresh_actions or versions or files or images or args.refresh_images):
        parser.error("write needs --action, --refresh-actions, --requirement, --hash-file, --image or "
                     "--refresh-images")
    changed, staging = 0, Staging()
    if targets or args.refresh_actions:
        changed += write_actions(upstream, targets, args.refresh_actions, root, staging=staging)
    if versions or files:
        changed += write_requirements(upstream, versions, files, root, staging=staging)
    if images or args.refresh_images:
        changed += write_images(upstream, images, args.refresh_images, root, staging=staging)
    # Every kind is read and resolved before any file is written.
    staging.commit()
    print(f"{changed} change(s) written; nothing was committed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
