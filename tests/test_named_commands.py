"""The commands that Pseudolife's own messages and help texts name must work
as printed (#2750): a person sees an error about something else, and an agent
follows the text literally.

The texts are read from the sources, so a new message is covered without an
entry here. Three things are checked:

- a script under ``ops/`` exists, and each option beside it is one that the
  script takes, in that script's spelling (``--client`` for ``install.sh``,
  ``-Client`` for ``install.ps1``);
- a ``pseudolife-mcp`` command exists, with the options beside it;
- a named evaluation script or document is in the repository.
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
    # Its comments are its text: a person edits the copy of it.
    found["ops/.env.example"] = (ROOT / "ops" / ".env.example").read_text(encoding="utf-8")
    return found


SCRIPT = re.compile(r"\bops[/\\]([A-Za-z][\w-]*)\.(\*|(?:sh|ps1)(?:\|\.(?:sh|ps1))?)")
OPTION = re.compile(r"(?<![\w-])(--[a-z][a-z0-9-]*|-[A-Z][A-Za-z]+)")
# Where a command ends inside a sentence or a string.
COMMAND_END = re.compile(r"[`;|)\"]|\.\s|,\s|\n\s*\n|\bops[/\\]|\bpseudolife-mcp\b")


def _options(text: str, start: int) -> list[str]:
    """The options of the command that ends at ``start``: what follows it
    directly, each with its value, and not an option named later in prose."""
    tail = text[start:start + 400]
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
        return set(re.findall(r"(?<![\w-])--[a-z][a-z0-9-]*(?=[=*|)\s])", "\n".join(
            line for line in source.splitlines() if re.match(r"\s*(?:-\w\|)?--[a-z]", line))))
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
            known = {option.lower() if kind == "ps1" else option
                     for option in _script_options(name, kind)}
            for option in options:
                if (option.lower() if kind == "ps1" else option) not in known:
                    faults.append(f"{where}: ops/{name}.{kind} takes no {option}")
    return faults


def _client_commands() -> set[str]:
    listed = re.findall(r"^  ([a-z][a-z-]+)(?:  |$)", (CLIENT / "cli_help.txt").read_text(encoding="utf-8"),
                        flags=re.M)
    assert len(listed) > 20, "the client's help lists its commands differently now"
    # Commands that only a program runs are not in the help.
    dispatch = "".join((CLIENT / name).read_text(encoding="utf-8") 
                       for name in ("main.rs", "cli.rs", "extractor_shim/mod.rs"))
    return set(listed) | set(re.findall(r'"([a-z][a-z-]+)"', dispatch))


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
                if f'"{option}' not in literals:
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


def test_a_restore_that_is_offered_as_the_way_back_restores():
    """`restore` without its apply option only rehearses, so a text that
    offers it as the way back must name that option."""
    for script, option in (("backup.sh", "--apply"), ("backup.ps1", "-Apply")):
        source = (ROOT / "ops" / script).read_text(encoding="utf-8-sig")
        hint = source.split("To restore the last good backup instead:", 1)[1][:200]
        assert option in hint, script
    for script, option in (("restore.sh", "--apply"), ("restore.ps1", "-Apply")):
        source = (ROOT / "ops" / script).read_text(encoding="utf-8-sig")
        passed = next(line for line in source.splitlines() if "Rehearsal PASSED" in line)
        assert f"run the same command with {option}" in passed, script


def test_the_checks_see_each_kind_of_fault():
    """The faults of #2750, and beside each the text that is right."""
    assert script_faults({"x": "re-run ops/install.* --client <client>"})
    assert script_faults({"x": "rerun ops/install.* with --client claude-desktop"})
    assert not script_faults({"x": "ops/install.* writes it"})
    assert not script_faults({"x": "ops/update.ps1|.sh pass it explicitly via --env-file"})
    assert script_faults({"x": r"ops\install.ps1 --client codex"})
    assert script_faults({"x": "ops/install.sh\n# -Extractor claude-only"})
    assert script_faults({"x": "`ops/install.ps1|.sh\n# -Extractor claude-only`"})
    assert script_faults({"x": "ops/installer.sh"})
    assert not script_faults({"x": r"ops/install.sh --client codex (Windows: ops\install.ps1 -Client codex)"})
    assert client_faults({"x": "run `pseudolife-mcp bakcup`"})
    assert client_faults({"x": "run `pseudolife-mcp backup --no-such-option`",
                          "rust/shim/a.rs": '"--out"'})
    assert not client_faults({"x": "run `pseudolife-mcp backup --out <folder>`",
                              "rust/shim/a.rs": '"--out"'})
    assert file_faults({"x": "(evals/digest_sidecar_probe.py)"})
    assert not file_faults({"x": "(evals/claude_shim.py)"})
