"""The commands that Pseudolife's own messages and help texts name must work
as printed (#2750): a person sees an error about something else, and an agent
follows the text literally.

The texts are read from the sources, so a new message is covered without an
entry here. Three things are checked:

- a script named with its folder ``ops/`` exists, and each option beside it is
  one that the script takes, in that script's spelling (``--client`` for
  ``install.sh``, ``-Client`` for ``install.ps1``);
- a ``pseudolife-mcp`` command that a backtick opens exists, and each option
  beside it is an option of some command of the client. Whether it is one of
  that command, and its subcommands, are not checked;
- a named evaluation script, guide or runbook is in the repository.

The command that a held backup prints is put together when it runs, so
``test_ops_backup_integrity.py`` checks it there.
"""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CLIENT = ROOT / "rust" / "shim" / "src"
DAEMON = ROOT / "rust" / "daemon" / "src"

TEXT_FILES = (".txt", ".json", ".jsonl")
# Recorded inputs of unit tests, not texts that anybody is shown.
TEST_PARTS = {"tests", "testdata", "fixtures"}


def _is_test_file(path: Path) -> bool:
    return (bool(TEST_PARTS & set(path.parts)) or path.stem == "tests"
            or path.stem.endswith("_tests") or path.stem.startswith("test_"))


def _rust_text(source: str) -> str:
    """The code of a Rust file, its comments and unit tests removed and its
    continued string literals joined."""
    source = re.sub(r"^#\[cfg\((?:all\()?test\b[^\n]*\n(?:#\[[^\n]*\n)*mod \w+ \{\n.*?^\}$", "", source,
                    flags=re.M | re.S)
    source = re.sub(r"^\s*//.*$", "", source, flags=re.M)
    source = re.sub(r"\\\n\s*", "", source)
    return source.replace("\\\\", "\\").replace('\\"', '"').replace("\\n", "\n")


def _script_text(source: str) -> str:
    """A script without its comments: what it prints is in its code."""
    source = re.sub(r"<#.*?#>", "", source, flags=re.S)
    return re.sub(r"^\s*#.*$", "", source, flags=re.M)


def _texts() -> dict[str, str]:
    found: dict[str, str] = {}
    for folder in (CLIENT, DAEMON):
        for path in sorted(folder.rglob("*")):
            relative = path.relative_to(ROOT)
            if not path.is_file() or _is_test_file(relative):
                continue
            if path.suffix == ".rs":
                found[relative.as_posix()] = _rust_text(path.read_text(encoding="utf-8"))
            elif path.suffix in TEXT_FILES:
                text = path.read_text(encoding="utf-8")
                if path.suffix != ".txt":
                    text = text.replace("\\n", "\n").replace('\\"', '"').replace("\\\\", "\\")
                found[relative.as_posix()] = text
    for path in sorted((ROOT / "ops").iterdir()):
        if path.suffix in (".sh", ".ps1"):
            found[f"ops/{path.name}"] = _script_text(path.read_text(encoding="utf-8-sig"))
    # An agent follows the plugin's commands literally.
    for path in sorted((ROOT / "plugin" / "commands").glob("*.md")):
        found[path.relative_to(ROOT).as_posix()] = path.read_text(encoding="utf-8")
    # Its comments are its text: a person edits the copy of it.
    found["ops/.env.example"] = (ROOT / "ops" / ".env.example").read_text(encoding="utf-8")
    return found


SCRIPT = re.compile(r"\bops[/\\]([A-Za-z][\w-]*)\.(\*|(?:sh|ps1)(?:\|\.(?:sh|ps1))?)")
# Before a script's path: it is the value of another command's option, as in
# ``Test-Path -LiteralPath '...' -PathType Leaf``, so nothing runs it there.
LOOKED_FOR = re.compile(r"""(?<![\w-])-(?:Literal)?Path\s+(?:'[^'\n]*|"[^"\n]*|[^\s'"]*)$""", re.I)
OPTION = re.compile(r"(?<![\w-])(--?[A-Za-z][A-Za-z0-9-]*)")
# Where a command ends inside a sentence or a string.
COMMAND_END = re.compile(r"[`;|)\"]|\.\s|,\s|\n\s*\n|\bops[/\\]|\bpseudolife-mcp\b")


def _options(text: str, start: int) -> list[str]:
    """The options of the command that ends at ``start``: what follows it
    directly, each with its value, and not an option named later in prose."""
    # "`ops/install.sh` with `--client codex`" closes the script's backtick.
    tail = re.sub(r"^`,? with `?", " ", text[start:start + 400])
    end = COMMAND_END.search(tail)
    tail = re.sub(r"\n\s*#?\s*", " ", tail[:end.start()] if end else tail)
    tail = re.sub(r"<[^>]*>", "<value>", tail)
    found: list[str] = []
    takes_value = True  # "with" between a script and its first option
    for word in tail.split():
        option = OPTION.match(word)
        if option:
            found.append(option.group(1))
        elif not takes_value:
            break
        takes_value = bool(option)
    return found


def _script_options(name: str, kind: str) -> set[str]:
    if (name, kind) == ("install", "sh"):
        name = "install-native"  # which install.sh runs with its own arguments
    source = (ROOT / "ops" / f"{name}.{kind}").read_text(encoding="utf-8-sig")
    if kind == "sh":
        # The arms of the script's own ``case``, not an option that it gives
        # to another program.
        arms = re.findall(r"^\s*((?:-{1,2}[\w-]+(?:=[\w*]+)?\s*\|\s*)*-{1,2}[\w-]+(?:=[\w*]+)?)\)", source,
                          flags=re.M)
        return {option.strip().split("=")[0] for arm in arms for option in arm.split("|")}
    block = re.search(r"^param\s*\((.*?)^\)", source, flags=re.S | re.M)
    names = re.findall(r"\$([A-Za-z]\w*)", block.group(1)) if block else []
    return {f"-{option}" for option in names}


def script_faults(texts: dict[str, str]) -> list[str]:
    faults = []
    for where, text in texts.items():
        for match in SCRIPT.finditer(text):
            name, kind = match.groups()
            options = _options(text, match.end())
            if kind not in ("sh", "ps1"):
                if options:
                    faults.append(f"{where}: ops/{name}.{kind} beside {options[0]}: the two scripts "
                                  "spell their options differently, so name each script")
                continue
            if not (ROOT / "ops" / f"{name}.{kind}").is_file():
                faults.append(f"{where}: ops/{name}.{kind} does not exist")
                continue
            if LOOKED_FOR.search(text[text.rfind("\n", 0, match.start()) + 1:match.start()]):
                continue
            known = {option.lower() if kind == "ps1" else option
                     for option in _script_options(name, kind)}
            for option in options:
                if (option.lower() if kind == "ps1" else option) not in known:
                    faults.append(f"{where}: ops/{name}.{kind} takes no {option}")
    return faults


# Commands that the help leaves out, because the installers, the client or a
# service run them and not a person.
INTERNAL_COMMANDS = {
    "extractor-shim": "a login task or service starts it",
    "installer": "the installers run its steps",
    "move-target": "`move` runs it on the other computer",
    "private-path-check": "the client asks a new release before it switches to it",
    "token-address-check": "the client asks a new release before it switches to it",
    "tunnel": "retired; it only answers what to use instead",
}


def _client_commands() -> set[str]:
    text = (CLIENT / "cli_help.txt").read_text(encoding="utf-8")
    # A command stands at the modes' own depth, its description deeper.
    modes = text.split("\nmodes:\n", 1)[1].split("\n\n", 1)[0]
    listed = set(re.findall(r"^  ([a-z][a-z-]+) ", modes, flags=re.M))
    assert {"doctor", "update", "conductor-watch", "maintainer"} <= listed, listed
    assert not listed & set(INTERNAL_COMMANDS), "a command in the help is not internal"
    return listed | set(INTERNAL_COMMANDS)


def client_faults(texts: dict[str, str]) -> list[str]:
    commands = _client_commands()
    literals = "\n".join(text for where, text in texts.items()
                         if where.startswith("rust/shim/") and where.endswith(".rs"))
    faults = []
    for where, text in texts.items():
        # Only what is marked as a command: a backtick opens it.
        for match in re.finditer(r"`pseudolife-mcp ([a-z][a-z-]+)", text):
            if match.group(1) not in commands:
                faults.append(f"{where}: `pseudolife-mcp {match.group(1)}` is no command")
                continue
            for option in _options(text, match.end()):
                if f'"{option}"' not in literals and f'"{option}=' not in literals:
                    faults.append(f"{where}: `pseudolife-mcp {match.group(1)}` takes no {option}")
    return faults


def file_faults(texts: dict[str, str]) -> list[str]:
    faults = []
    for where, text in texts.items():
        for name in re.findall(r"(?<![\w/.-])((?:evals|docs/guide|docs/runbooks)/[\w/.-]+\.(?:py|md|json))\b",
                               text):
            if not (ROOT / name).is_file():
                faults.append(f"{where}: {name} does not exist")
    return faults


def test_a_script_is_named_with_its_own_options():
    assert script_faults(_texts()) == []


def test_a_client_command_exists_with_its_options():
    assert client_faults(_texts()) == []


def test_a_named_file_is_in_the_repository():
    assert file_faults(_texts()) == []


def test_the_checks_see_each_kind_of_fault():
    """The faults of #2750, and beside each the text that is right."""
    assert script_faults({"x": "re-run ops/install.* --client <client>"})
    assert script_faults({"x": "rerun ops/install.* with --client claude-desktop"})
    assert not script_faults({"x": "ops/install.* writes it"})
    assert not script_faults({"x": "ops/update.ps1|.sh pass it explicitly via --env-file"})
    assert script_faults({"x": r"ops\install.ps1 --client codex"})
    assert script_faults({"x": "ops/install.sh\n# -Extractor claude-only"})
    assert script_faults({"x": "`ops/install.ps1|.sh\n# -Extractor claude-only`"})
    for wrong in ("--Client", "-client", "-Client"):
        assert script_faults({"x": f"ops/install.sh {wrong} codex"}), wrong
    assert script_faults({"x": "ops/installer.sh"})
    assert not script_faults({"x": r"ops/install.sh --client codex (Windows: ops\install.ps1 -Client codex)"})
    # An option beside a script, across the backtick that closes its name.
    assert script_faults({"x": "run `ops/backup.sh` with `--no-such-option`"})
    assert not script_faults({"x": "run `ops/backup.sh` with `--keep-days 3`"})
    # An option that the script only gives to another program.
    assert script_faults({"x": "ops/restore.sh --volumes-from x"})
    # A script that another command only looks for: the options are that command's.
    for look in ("-LiteralPath '@\\ops\\backup.ps1'", "-Path ops/backup.ps1", '-literalpath "C:\\a b\\ops\\backup.ps1"'):
        assert not script_faults({"x": f"if (-not (Test-Path {look} -PathType Leaf)) {{"}), look
        assert script_faults({"x": f"Test-Path {look.replace('backup', 'bakcup')}"}), look
    for call in ("& '@\\ops\\backup.ps1'", "pwsh -File ops/backup.ps1", "Start-Process -FilePath ops/backup.ps1",
                 "Set-Location -Path 'C:\\x'; & 'C:\\ops\\backup.ps1'"):
        assert script_faults({"x": f"{call} -PathType Leaf"}), call
    assert client_faults({"x": "run `pseudolife-mcp bakcup`"})
    # Words of the help that are no command.
    for word in ("sanitize", "are", "file", "help-options"):
        assert client_faults({"x": f"run `pseudolife-mcp {word}`"}), word
    assert client_faults({"x": "run `pseudolife-mcp backup --no-such-option`",
                          "rust/shim/a.rs": '"--out"'})
    assert not client_faults({"x": "run `pseudolife-mcp backup --out <folder>`",
                              "rust/shim/a.rs": '"--out"'})
    # The beginning of an option, and an option of one letter.
    assert client_faults({"x": "run `pseudolife-mcp backup --ou x`", "rust/shim/a.rs": '"--out"'})
    assert client_faults({"x": "run `pseudolife-mcp backup -z`", "rust/shim/a.rs": '"-h"'})
    assert not client_faults({"x": "run `pseudolife-mcp backup -h`", "rust/shim/a.rs": '"-h"'})
    assert script_faults({"x": "ops/backup.sh -z"})
    assert not script_faults({"x": "ops/install.sh -h"})
    assert file_faults({"x": "(evals/digest_sidecar_probe.py)"})
    assert not file_faults({"x": "(evals/claude_shim.py)"})
