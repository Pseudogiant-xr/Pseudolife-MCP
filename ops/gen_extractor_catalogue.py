#!/usr/bin/env python3
"""Write the marked copies of the extractor modes and dreamer models from
ops/extractor_catalogue.toml, the one list a person edits.

    python ops/gen_extractor_catalogue.py          # rewrite the marked copies
    python ops/gen_extractor_catalogue.py --check  # exit 1 naming each stale copy
    python ops/gen_extractor_catalogue.py --steps  # what adding a model takes

One rule decides every case: this script writes only between a pair of its
own marker comments, which it finds by their exact text,

    # >>> extractor catalogue: NAME >>>
    # <<< extractor catalogue: NAME <<<

(`//` in TypeScript and Rust, `<!-- ... -->` in Markdown). It never finds a
place to write by the text around it. A marker that is missing, repeated,
unpaired, out of order or unknown refuses, naming the file and the marker.

A copy where a marker cannot go, or would be seen, is kept by hand: HAND
lists each with the reason. This script neither reads nor writes those;
tests/test_extractor_model_lists.py checks each one's ids and named default
against the catalogue, and runs the --check comparison on the marked ones.

Every block of every file is rendered before the first write, and a file is
replaced whole, so a refusal leaves nothing half-written. Writing also
regenerates llms-full.txt (ops/gen_llms_txt.py), which copies the guide.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import datetime
from functools import partial
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib
from typing import Callable

ROOT = Path(__file__).resolve().parent.parent
CATALOGUE = "ops/extractor_catalogue.toml"
COMMAND = "python ops/gen_extractor_catalogue.py"
FAMILIES = {"claude": re.compile(r"claude-[a-z0-9][a-z0-9.-]*[a-z0-9]"),
            "openai": re.compile(r"gpt-[a-z0-9][a-z0-9.-]*[a-z0-9]")}
# Levels the Claude CLI takes; the Codex CLI's differ only at the ends.
EFFORTS = ("low", "medium", "high", "xhigh", "max")
# Not strftime's month names, which follow the host's locale.
MONTHS = ("January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
          "November", "December")
MODE_ID = re.compile(r"[a-z][a-z-]*[a-z]")
# Text an installer prints inside a double-quoted string, where sh and
# PowerShell would expand or end on these. PowerShell also ends a double-
# quoted string at a typographic double quote (U+201C, U+201D, U+201E).
UNSAFE = re.compile('["$`\\\\\u201c\u201d\u201e]')
# A comment that opens like one of this script's markers. Its whole text must
# then be exactly one of its file's markers; prose naming them is no marker.
MARKER = re.compile(r"^\s*(?:#|//|<!--)\s*(?:>>>|<<<) extractor catalogue:")


class CatalogueError(Exception):
    """The catalogue or a target file is not in a shape this script writes."""


# ── the catalogue ────────────────────────────────────────────────────────────


@dataclass(frozen=True)
class Family:
    key: str
    default: str
    decision: str
    autostart_note: str
    shims_first: str | None
    models: tuple[dict, ...]
    default_effort: str | None = None
    retired: tuple[dict, ...] = ()

    @property
    def ids(self) -> list[str]:
        """Catalogue order: the Console's, the panel's, the Codex shim's."""
        return [m["id"] for m in self.models]

    def led_by(self, first: str | None) -> list[str]:
        ids = self.ids
        return ids if first is None else [first] + [i for i in ids if i != first]

    @property
    def installer_order(self) -> list[str]:
        """The installers, the autostart help and the guide: default first."""
        return self.led_by(self.default)

    @property
    def shims_order(self) -> list[str]:
        """The native shims' /models lists."""
        return self.led_by(self.shims_first)

    def model(self, model_id: str) -> dict:
        return next(m for m in self.models if m["id"] == model_id)


@dataclass(frozen=True)
class Catalogue:
    modes: tuple[dict, ...]
    menu_order: tuple[str, ...]
    menu_enter: str
    aliases: dict
    claude: Family
    openai: Family

    @property
    def mode_ids(self) -> list[str]:
        return [m["id"] for m in self.modes]

    def mode(self, mode_id: str) -> dict:
        return next(m for m in self.modes if m["id"] == mode_id)

    def family(self, key: str) -> Family:
        return self.claude if key == "claude" else self.openai


def _fields(where: str, table: dict, required: set[str], optional: set[str] = frozenset()) -> None:
    if not isinstance(table, dict):
        raise CatalogueError(f"{where} is not a table")
    missing, unknown = required - table.keys(), table.keys() - required - optional
    if missing or unknown:
        raise CatalogueError(f"{where}: missing {sorted(missing)}, unknown {sorted(unknown)}")
    for key, value in table.items():
        texts = value if isinstance(value, list) else [value]
        for text in texts:
            if not isinstance(text, str) or not text.strip():
                raise CatalogueError(f"{where}.{key} must be non-empty text")
            for line in text.split("\n"):
                if line != line.strip() or not line:
                    raise CatalogueError(f"{where}.{key} has a blank line or spaces at a line's end")


def _unsafe(where: str, text: str) -> None:
    if UNSAFE.search(text):
        raise CatalogueError(f"{where} holds one of \" $ ` \\ or a typographic double quote, which an "
                             "installer's quoted string would expand or end at; reword it without them")


def _check_keys(where: str, table: object, keys: set[str]) -> None:
    if not isinstance(table, dict) or set(table) != keys:
        raise CatalogueError(f"{where} must hold exactly {sorted(keys)}")


def load(root: Path = ROOT) -> Catalogue:
    """Read and check the catalogue."""
    try:
        # A Windows checkout writes CRLF, which a multi-line string would keep.
        data = tomllib.loads((root / CATALOGUE).read_bytes().decode("utf-8").replace("\r\n", "\n"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise CatalogueError(f"{CATALOGUE}: {error}") from error
    _check_keys(CATALOGUE, data, {"extractor", "family"})
    extractor = data["extractor"]
    _check_keys("[extractor]", extractor, {"menu_order", "menu_enter", "aliases", "mode"})
    modes = extractor["mode"]
    for index, mode in enumerate(modes):
        where = f"[[extractor.mode]] {index + 1}"
        _fields(where, mode, {"id", "menu", "asks", "guide_primary", "guide_sidecar"})
        if not MODE_ID.fullmatch(mode["id"]):
            raise CatalogueError(f"{where}: {mode['id']!r} is not a mode name")
        _unsafe(f"{where}.menu", mode["menu"])
        _unsafe(f"{where}.asks", mode["asks"])
        for key in ("guide_primary", "guide_sidecar"):
            if "|" in mode[key] or "\n" in mode[key]:
                raise CatalogueError(f"{where}.{key} must be one line without |")
    ids = [m["id"] for m in modes]
    if len(set(ids)) != len(ids):
        raise CatalogueError("[[extractor.mode]] names a mode twice")
    if sorted(extractor["menu_order"]) != sorted(ids):
        raise CatalogueError("[extractor].menu_order must name every mode once")
    if extractor["menu_enter"] not in ids:
        raise CatalogueError("[extractor].menu_enter is not a mode")
    aliases = extractor["aliases"]
    for alias, mode in aliases.items():
        if alias in ids or mode not in ids or not MODE_ID.fullmatch(alias):
            raise CatalogueError(f"[extractor.aliases] {alias} must be a retired name for a mode")
    _check_keys("[family]", data["family"], set(FAMILIES))
    families = {}
    seen: set[str] = set()
    for key, pattern in FAMILIES.items():
        table = data["family"][key]
        if not isinstance(table, dict):
            raise CatalogueError(f"[family.{key}] is not a table")
        _fields(f"[family.{key}]", {k: v for k, v in table.items() if k not in ("model", "retired")},
                {"default", "default_decision", "autostart_note"}, {"shims_first", "default_effort"})
        if table.get("default_effort", EFFORTS[0]) not in EFFORTS:
            raise CatalogueError(f"[family.{key}].default_effort must be one of {', '.join(EFFORTS)}")
        if table["autostart_note"].split("\n")[0].count("{installer}") != 1:
            raise CatalogueError(f"[family.{key}].autostart_note must name {{installer}} once, on its first line")
        models = table.get("model")
        if not isinstance(models, list) or not models:
            raise CatalogueError(f"[family.{key}] has no [[family.{key}.model]]")
        for index, model in enumerate(models):
            where = f"[[family.{key}.model]] {index + 1}"
            _fields(where, model, {"id", "label", "console", "menu", "guide"})
            if not pattern.fullmatch(model["id"]):
                raise CatalogueError(f"{where}: {model['id']!r} is not a {key} model id")
            if model["id"] in seen:
                raise CatalogueError(f"{where}: {model['id']} is listed twice")
            seen.add(model["id"])
            for field in ("label", "console", "menu"):
                _unsafe(f"{where}.{field}", model[field])
                if "\n" in model[field]:
                    raise CatalogueError(f"{where}.{field} must be one line")
        family = Family(key, table["default"], table["default_decision"], table["autostart_note"],
                        table.get("shims_first"), tuple(models), table.get("default_effort"),
                        tuple(table.get("retired", [])))
        for field in ("default", "shims_first"):
            if table.get(field) is not None and table[field] not in family.ids:
                raise CatalogueError(f"[family.{key}].{field} {table[field]!r} is not one of its models")
        if family.default not in family.decision:
            raise CatalogueError(f"[family.{key}].default_decision does not name the default {family.default}")
        for index, gone in enumerate(family.retired):
            where = f"[[family.{key}.retired]] {index + 1}"
            _fields(where, gone, {"id", "successor", "retired_on"})
            if not pattern.fullmatch(gone["id"]) or gone["id"] in seen:
                raise CatalogueError(f"{where}: {gone['id']!r} must be a {key} model id that no list still offers")
            if gone["successor"] not in family.ids:
                raise CatalogueError(f"{where}: its successor {gone['successor']!r} is not one of the family's models")
            try:
                retired_on(gone)
            except ValueError as error:
                raise CatalogueError(f"{where}.retired_on must be a date like 2026-12-23") from error
            seen.add(gone["id"])
        families[key] = family
    return Catalogue(tuple(modes), tuple(extractor["menu_order"]), extractor["menu_enter"],
                     dict(aliases), families["claude"], families["openai"])


def retired_on(gone: dict) -> str:
    """The provider's retirement date as every message says it."""
    day = datetime.date.fromisoformat(gone["retired_on"])
    return f"{day.day} {MONTHS[day.month - 1]} {day.year}"


# ── rendering helpers ────────────────────────────────────────────────────────


def wrap(head: str, tokens: list[str], cont: str, width: int) -> list[str]:
    """Greedy fill: tokens joined by spaces after head, continued after cont."""
    lines, line, fresh = [], head, True
    for token in tokens:
        candidate = line + ("" if fresh else " ") + token
        if not fresh and len(candidate) > width:
            lines.append(line)
            line = cont + token
        else:
            line = candidate
        fresh = False
    lines.append(line)
    return lines


def numbers(count: int, style: str) -> tuple[str, str]:
    """The prompt's choices and the refusal's, as each menu words them."""
    if style == "range":
        return f"1-{count}", f"1-{count}"
    listed = [str(n) for n in range(1, count + 1)]
    return "/".join(listed), ", ".join(listed[:-1]) + f" or {listed[-1]}"


def menu_lines(entries: list[tuple[str, str]], shell: str) -> list[str]:
    pad = max(len(name) for name, _ in entries) + 1
    out = []
    for n, (name, note) in enumerate(entries, 1):
        if shell == "sh":
            out.append(f'        echo "  {n}) {name.ljust(pad)}— {note}"')
        else:
            out.append(f'        Write-Host "  {n}) {name.ljust(pad)}- {note.replace("—", "-")}"')
    return out


# Each family's menu words its choices as it always has: the Claude menu
# "1-8", the GPT menu "1/2/3/4/5/6".
MENU_STYLE = {"claude": "range", "openai": "list"}


def sh_mode_menu(cat: Catalogue) -> list[str]:
    order = list(cat.menu_order)
    enter = order.index(cat.menu_enter) + 1
    prompt, answer = numbers(len(order), "range")
    out = menu_lines([(m, cat.mode(m)["menu"]) for m in order], "sh")
    out += ['        while [ -z "$EXTRACTOR" ]; do',
            f'            printf "Choose {prompt} (Enter = {enter}, {cat.menu_enter}): "',
            "            read -r choice",
            '            case "$choice" in']
    for n, mode in enumerate(order, 1):
        out.append(f'                {chr(34) * 2 + "|" if n == enter else ""}{n}) EXTRACTOR={mode} ;;')
    out += [f'                *) echo "  please answer {answer}" ;;', "            esac"]
    return out


def ps_mode_menu(cat: Catalogue) -> list[str]:
    order = list(cat.menu_order)
    enter = order.index(cat.menu_enter) + 1
    prompt, answer = numbers(len(order), "range")
    out = menu_lines([(m, cat.mode(m)["menu"]) for m in order], "ps")
    out += ["        while (-not $Extractor) {",
            f'            $choice = Read-Host "Choose {prompt} (Enter = {enter}, {cat.menu_enter})"',
            "            switch ($choice) {"]
    for n, mode in enumerate(order, 1):
        if n == enter:
            out.append(f'                "" {{ $Extractor = "{mode}" }}')
        out.append(f'                "{n}" {{ $Extractor = "{mode}" }}')
    out += [f'                default {{ Write-Host "  please answer {answer}" }}', "            }"]
    return out


def mode_question(shell: str, cat: Catalogue) -> list[str]:
    """What each mode costs, for the user of an agent that runs the installer."""
    flag, needs = ("--extractor", " --extractor-url <url> --model <name>") if shell == "sh" else (
        "-Extractor", " -ExtractorUrl <url> -Model <name>")
    out = []
    for mode in cat.modes:
        line = f"     {flag} {mode['id']}{needs if mode['id'].startswith('endpoint') else ''}: {mode['asks']}."
        out.append(f'    echo "{line}"' if shell == "sh" else f'    Write-Host "{line}"')
    return out


def sh_model_menu(key: str, cat: Catalogue) -> list[str]:
    family = cat.family(key)
    order = family.installer_order
    prompt, answer = numbers(len(order), MENU_STYLE[key])
    out = menu_lines([(m, family.model(m)["menu"]) for m in order], "sh")
    out += ['        while [ -z "$MODEL" ]; do',
            f'            printf "Choose {prompt} (Enter = 1): "',
            "            read -r choice",
            '            case "$choice" in']
    for n, model in enumerate(order, 1):
        out.append(f'                {chr(34) * 2 + "|" if n == 1 else ""}{n}) MODEL={model} ;;')
    out += [f'                *) echo "  please answer {answer}" ;;', "            esac", "        done",
            "    else", f"        MODEL={family.default}"]
    return out


def ps_model_menu(key: str, cat: Catalogue) -> list[str]:
    family = cat.family(key)
    order = family.installer_order
    prompt, answer = numbers(len(order), MENU_STYLE[key])
    out = menu_lines([(m, family.model(m)["menu"]) for m in order], "ps")
    out += ["        while (-not $Model) {",
            f'            switch (Read-Host "Choose {prompt} (Enter = 1)") {{']
    for n, model in enumerate(order, 1):
        arm = '{ $_ -in "", "1" }' if n == 1 else f'"{n}"'
        out.append(f'                {arm} {{ $Model = "{model}" }}')
    out += [f'                default {{ Write-Host "  please answer {answer}" }}', "            }", "        }",
            "    } else {", f'        $Model = "{family.default}"']
    return out


def sh_lists(cat: Catalogue) -> list[str]:
    return [f'EXTRACTOR_MODES="{" ".join(cat.mode_ids)}"',
            f'CLAUDE_MODELS="{" ".join(cat.claude.installer_order)}"',
            f'OPENAI_MODELS="{" ".join(cat.openai.installer_order)}"']


def sh_aliases(cat: Catalogue) -> list[str]:
    return [f"    {alias}) extractor_alias={mode} ;;" for alias, mode in cat.aliases.items()]


def _ps_items(items: list[str], close: str) -> list[str]:
    return [f'"{item}",' for item in items[:-1]] + [f'"{items[-1]}"{close}']


def ps_lists(cat: Catalogue) -> list[str]:
    out = []
    for name, items in (("extractorModes", cat.mode_ids), ("claudeModels", cat.claude.installer_order),
                        ("openaiModels", cat.openai.installer_order)):
        out += wrap(f"${name} = @(", _ps_items(items, ")"), "    ", 90)
    return out


def ps_aliases(cat: Catalogue) -> list[str]:
    pairs = [f'"{alias}" = "{mode}"' for alias, mode in cat.aliases.items()]
    return (["$extractorAliases = @{"]
            + ["    " + "; ".join(pairs[i:i + 2]) for i in range(0, len(pairs), 2)] + ["}"])


def sh_retired(cat: Catalogue) -> list[str]:
    return [f'                {mode.split("-")[0]}-*:{gone["id"]}|sidecar:{gone["id"]}) retired_model {gone["successor"]} "{retired_on(gone)}" ;;'
            for mode, family in (("claude-*", cat.claude), ("openai-*", cat.openai)) for gone in family.retired]


def ps_retired(cat: Catalogue) -> list[str]:
    return ["$retiredModels = @{"] + [
        f'    "{gone["id"]}" = @("{gone["successor"]}", "{retired_on(gone)}")'
        for family in (cat.claude, cat.openai) for gone in family.retired] + ["}"]


def ps_validate_set(cat: Catalogue) -> list[str]:
    cont = " " * 17
    modes = [f'"{m}",' for m in ["", *cat.mode_ids]]
    return wrap("    [ValidateSet(", modes, cont, 90) + wrap(cont, _ps_items(list(cat.aliases), ")]"), cont, 90)


def autostart_help(key: str, label: str, installer: str, cat: Catalogue) -> list[str]:
    """The autostart scripts' help comment: the list, then the note, whose
    first line is filled with it and whose other lines stay as written."""
    family = cat.family(key)
    first, *rest = family.autostart_note.replace("{installer}", installer).split("\n")
    listed = ", ".join(m + (" (default)" if m == family.default else "") for m in family.installer_order)
    return (wrap("#   ", f"{label} models: {listed} {first}".split(" "), "#   ", 81)
            + [f"#   {line}" for line in rest])


def default_line(key: str, line: str, cat: Catalogue) -> list[str]:
    """One line of code that names the family's default."""
    return [line.replace("<default>", cat.family(key).default)]


def dreamer_rows(cat: Catalogue) -> list[str]:
    dump = lambda text: json.dumps(text, ensure_ascii=False)  # noqa: E731
    return [f"  {{ id: {dump(m['id'])}, label: {dump(m['label'])}, note: {dump(m['console'])} }},"
            for family in (cat.claude, cat.openai) for m in family.models]


def rust_ids(key: str, cat: Catalogue) -> list[str]:
    return [f'                "{model}",' for model in cat.family(key).shims_order]


def rust_efforts(cat: Catalogue) -> list[str]:
    return [f'            ("{family.default}", "{family.default_effort}"),'
            for family in (cat.claude, cat.openai) if family.default_effort]


def rust_retired(cat: Catalogue) -> list[str]:
    return [f'    ("{gone["id"]}", "{gone["successor"]}", "{retired_on(gone)}"),'
            for family in (cat.claude, cat.openai) for gone in family.retired]


def rust_modes(cat: Catalogue) -> list[str]:
    return ([f"const MODES: [&str; {len(cat.modes)}] = ["] + [f'    "{m}",' for m in cat.mode_ids]
            + ["];"])


def guide_table(cat: Catalogue) -> list[str]:
    """The whole table: a comment between its rows would end it."""
    return ["| Mode | Primary extractor | Bundled sidecar |", "|---|---|---|"] + [
        f"| `{m['id']}` | {m['guide_primary']} | {m['guide_sidecar']} |" for m in cat.modes]


def guide_models(cat: Catalogue) -> list[str]:
    out = []
    for family, heading in ((cat.claude, "Claude"), (cat.openai, "OpenAI")):
        out.append(f"- {heading}:")
        for model in family.installer_order:
            first, *rest = family.model(model)["guide"].split("\n")
            out.append(f"  - `{model}`: {first}")
            out += [f"    {line}" for line in rest]
    return out


# ── the marked copies ────────────────────────────────────────────────────────


@dataclass(frozen=True)
class Block:
    """Whole lines between the start marker of `name` and its end marker."""
    name: str
    comment: str
    render: Callable[[Catalogue], list[str]]

    def marker(self, side: str) -> str:
        return f"{self.comment} {side} extractor catalogue: {self.name} {side}" + (
            " -->" if self.comment == "<!--" else "")


SH, PS, GUIDE = "ops/install-native.sh", "ops/install-native.ps1", "docs/guide/dreaming.md"
CONSOLE = "frontend/src/lib/dreamer.ts"
NATIVE_SHIM = "rust/shim/src/extractor_shim/config.rs"
DAEMON_RETIRED = "rust/daemon/src/dream/served.rs"
KNOBS = "rust/daemon/src/config_io/config-knobs.json"


def _autostart(key: str, label: str) -> dict[str, tuple[Block, ...]]:
    stem = {"claude": "ops/install-shim-autostart", "openai": "ops/install-codex-shim-autostart"}[key]
    return {
        f"{stem}.sh": (
            Block("help", "#", partial(autostart_help, key, label, "ops/install.sh")),
            Block("default", "#", partial(default_line, key, 'MODEL="<default>"')),
            Block("empty model", "#", partial(default_line, key, '[ -n "$MODEL" ] || MODEL="<default>"')),
        ),
        f"{stem}.ps1": (
            Block("help", "#", partial(autostart_help, key, label, "ops\\install.ps1")),
            Block("default", "#", partial(default_line, key, '    [string]$Model = "<default>",')),
        ),
    }


FILES: dict[str, tuple[Block, ...]] = {
    SH: (
        Block("lists", "#", sh_lists),
        Block("aliases", "#", sh_aliases),
        Block("mode question", "#", partial(mode_question, "sh")),
        Block("mode menu", "#", sh_mode_menu),
        Block("claude menu", "#", partial(sh_model_menu, "claude")),
        Block("openai menu", "#", partial(sh_model_menu, "openai")),
        Block("retired models", "#", sh_retired),
    ),
    PS: (
        Block("validate set", "#", ps_validate_set),
        Block("lists", "#", ps_lists),
        Block("aliases", "#", ps_aliases),
        Block("mode question", "#", partial(mode_question, "ps")),
        Block("mode menu", "#", ps_mode_menu),
        Block("claude menu", "#", partial(ps_model_menu, "claude")),
        Block("openai menu", "#", partial(ps_model_menu, "openai")),
        Block("retired models", "#", ps_retired),
    ),
    "ops/install.ps1": (Block("validate set", "#", ps_validate_set),),
    **_autostart("claude", "Claude"),
    **_autostart("openai", "OpenAI"),
    GUIDE: (Block("mode table", "<!--", guide_table), Block("models", "<!--", guide_models)),
    CONSOLE: (Block("dreamer models", "//", dreamer_rows),),
    NATIVE_SHIM: (
        Block("claude shim models", "//", partial(rust_ids, "claude")),
        Block("openai shim models", "//", partial(rust_ids, "openai")),
        Block("default effort", "//", rust_efforts),
        Block("retired models", "//", rust_retired),
        Block("managed claude default", "//", partial(
            default_line, "claude", '                Kind::Claude if managed => "<default>",')),
        Block("codex default", "//", partial(default_line, "openai", '                Kind::Codex => "<default>",')),
    ),
    DAEMON_RETIRED: (Block("retired models", "//", rust_retired),),
    "rust/shim/src/cli/installer/state.rs": (Block("installer modes", "//", rust_modes),),
}


# ── the copies kept by hand ──────────────────────────────────────────────────


@dataclass(frozen=True)
class Hand:
    """A copy this script never touches. `changes`: what makes a person edit
    it. `why`: why it has no marker."""
    path: str
    name: str
    changes: tuple[str, ...]
    why: str
    where: str = ""


MODEL_CHANGES = {"claude model": "a Claude model", "openai model": "a GPT model", "gpt version": "a new GPT version",
                 "retired model": "a model that leaves its list for [[family.<name>.retired]]"}
PROSE = "words inside a paragraph"
PRINTED = "--help prints it, so a marker would be seen"
PINNED = "the contract snapshots pin this file's bytes (rust/extractor_harness)"
LAST = "last, before \"extractor\": step 7 needs the native shim's order"
HAND: tuple[Hand, ...] = (
    Hand(KNOBS, "suggestions of memory.dream.extractor_model_override (the Extractor panel)",
         ("claude model", "openai model"), "JSON has no comments"),
    Hand(GUIDE, "Claude Console list", ("claude model",), PROSE),
    Hand(GUIDE, "GPT Console list", ("openai model",), PROSE),
    Hand(GUIDE, "Codex --model hint", ("openai model", "openai default"), "a command's comment, inside one line"),
    Hand(GUIDE, "GPT menu summary", ("openai model",), PROSE),
    Hand(GUIDE, "Claude default", ("claude default",), PROSE),
    Hand(GUIDE, "Codex default", ("openai default",), PROSE),
    Hand("docs/atlas/atlas.json", "Codex default", ("openai default",), "JSON has no comments"),
    Hand("evals/claude_shim.py", "/models list", ("claude model",), PINNED, LAST),
    Hand("evals/claude_shim.py", "default effort", ("claude default",), PINNED),
    Hand("evals/codex_shim.py", "retired models", ("retired model",), PINNED),
    Hand("evals/codex_shim.py", "/models list", ("openai model",), PINNED, LAST),
    Hand("evals/codex_shim.py", "--model default", ("openai default",), PINNED),
    Hand("evals/codex_shim.py", "usage line", ("openai default",), PINNED),
    Hand("evals/codex_shim.py", "GPT version served", ("openai default",), PINNED),
    Hand("ops/shim_autostart.py", "Claude default", ("claude default",), PINNED),
    Hand("ops/shim_autostart.py", "Codex default", ("openai default",), PINNED),
    Hand("ops/.env.example", "Claude default", ("claude default",), "copied whole into a new user's ops/.env"),
    Hand("ops/.env.example", "Codex default", ("openai default",), "copied whole into a new user's ops/.env"),
    Hand(SH, "usage text", ("mode",), PRINTED),
    Hand(PS, "header text", ("mode",), "the twin of the text install-native.sh --help prints"),
)


def _hand_step() -> str:
    lines = ["Edit the copies kept by hand (tests/test_extractor_model_lists.py names each one still stale):"]
    for hand in HAND:
        needs = [MODEL_CHANGES[change] for change in hand.changes if change in MODEL_CHANGES]
        if needs:
            lines.append(f"   - {hand.path}, {hand.name}: for {' or '.join(needs)}" + (f" ({hand.where})" if hand.where else ""))
    promoted = [f"{hand.path} ({hand.name})" for hand in HAND
                if any(change.endswith(" default") for change in hand.changes)
                and not any(change in MODEL_CHANGES for change in hand.changes)]
    return "\n".join(lines + ["   An addition leaves these alone; only promoting a default changes them: "
                              + ", ".join(promoted) + ", and the prose that records the decision ("
                              "the guide's -Model paragraph, the Claude autostart scripts' comments)"])


# What adding a model costs, in order. `--steps` prints it, and a write that
# changed the Console's list prints the two steps that follow from it.
CONSOLE_STEPS = (
    "Rebuild the Console: `npm --prefix frontend ci && npm --prefix frontend run build` (Node 22.12 or "
    "newer, any machine), and commit frontend/dist.",
    "Re-record the static-build snapshots, which name the new bundle: `python rust/daemon/harness/run.py "
    "golden --rust-bin <pseudolife-daemon> --only static-build --record-candidate --write`, once on Linux "
    "for static-build-linux.json (a Linux dev box) and once on Windows for static-build-windows.json (the "
    "Windows dev VM).",
)
STEPS = (
    "Edit ops/extractor_catalogue.toml: add the model at the end of its family, as an option (a family's "
    "default changes only after a measured extraction-ladder run).",
    _hand_step(),
    f"Run `{COMMAND}` (Python 3.11 or newer, any machine): it writes every marked copy, and llms-full.txt "
    "from the guide.",
    *CONSOLE_STEPS,
    "Re-record the knob table's echoes as the deliberate update rust/daemon/README.md describes: from rust/ "
    "on a dev machine, run `cargo test -p pseudolife-daemon --bin pseudolife-daemon "
    "config_io::tests::record_config_knobs -- --exact` with the write opt-in that README names, outside CI "
    "and Nextest, then run it again without the opt-in to check it.",
    "Re-record the Python shims' contract snapshots: `python rust/extractor_harness/run.py --binary "
    "<native client> --stub-exe <harness stub> --suite contract --record-goldens`, once on Linux for "
    "contract.linux.json (a Linux dev box) and once on Windows for contract.windows.json (the Windows dev VM).",
    "Review the knob table's diff, then set the sha256 pin in rust/daemon/harness/test_config_knobs_golden.py "
    "by hand to the hash its failure names.",
)


# ── files ────────────────────────────────────────────────────────────────────


@dataclass(frozen=True)
class Text:
    lines: list[str]
    eol: str
    bom: bool

    @classmethod
    def read(cls, path: Path) -> "Text":
        raw = path.read_bytes().decode("utf-8")
        bom = raw.startswith("\ufeff")
        raw = raw.removeprefix("\ufeff")
        crlf, lf = raw.count("\r\n"), raw.count("\n")
        if crlf and crlf != lf:
            raise CatalogueError(f"{path.name} mixes line endings")
        return cls(raw.replace("\r\n", "\n").split("\n"), "\r\n" if crlf else "\n", bom)

    def encode(self, lines: list[str]) -> bytes:
        return (("\ufeff" if self.bom else "") + self.eol.join(lines)).encode("utf-8")


def spans(path: str, lines: list[str]) -> dict[str, tuple[int, int]]:
    """Each block's lines, by name: between its two markers, found by their
    exact text. Anything else that opens like a marker refuses."""
    known = {block.marker(side): (block.name, side) for block in FILES[path] for side in (">>>", "<<<")}
    found: dict[str, tuple[int, int]] = {}
    opened: tuple[str, str, int] | None = None  # name, marker, first line of the block
    for index, line in enumerate(lines):
        if not MARKER.match(line):
            continue
        marker, where = line.strip(), f"{path}:{index + 1}"
        if marker not in known:
            raise CatalogueError(f"{where}: `{marker}` is not one of this file's markers, which are "
                                 + ", ".join(f"`{text}`" for text in known))
        name, side = known[marker]
        if name in found or opened and opened[1] == marker:
            raise CatalogueError(f"{where}: a second `{marker}`; keep one")
        if side == ">>>":
            if opened:
                raise CatalogueError(f"{where}: `{marker}` stands before the end marker of `{opened[1]}`")
            opened = (name, marker, index + 1)
        elif opened is None or opened[0] != name:
            raise CatalogueError(f"{where}: `{marker}` has no start marker before it")
        else:
            found[name] = (opened[2], index)
            opened = None
    if opened:
        raise CatalogueError(f"{path}: `{opened[1]}` has no end marker after it")
    missing = [block.marker(">>>") for block in FILES[path] if block.name not in found]
    if missing:
        raise CatalogueError(f"{path}: no " + ", ".join(f"`{marker}`" for marker in missing)
                             + "; restore the marker pair around its block")
    return found


def render(path: str, lines: list[str], cat: Catalogue) -> tuple[list[str], list[str]]:
    """The file's lines with every block rendered, and the names of the
    blocks that changed."""
    where, changed = spans(path, lines), []
    for block in sorted(FILES[path], key=lambda block: where[block.name], reverse=True):
        start, stop = where[block.name]
        new = block.render(cat)
        if lines[start:stop] != new:
            changed.append(block.name)
            lines = lines[:start] + new + lines[stop:]
    return lines, sorted(changed)


@dataclass(frozen=True)
class Result:
    path: str
    changed: list[str]
    data: bytes


def plan(root: Path = ROOT, cat: Catalogue | None = None) -> list[Result]:
    """Render every target; raise before anything is written."""
    cat = cat or load(root)
    results = []
    for path in FILES:
        try:
            text = Text.read(root / path)
        except OSError as error:
            raise CatalogueError(f"{path}: {error}") from error
        lines, changed = render(path, text.lines, cat)
        results.append(Result(path, changed, text.encode(lines)))
    return results


def write(path: Path, data: bytes) -> None:
    descriptor, temporary = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.")
    try:
        with os.fdopen(descriptor, "wb") as handle:
            handle.write(data)
        os.chmod(temporary, path.stat().st_mode)
        os.replace(temporary, path)
    except BaseException:
        if os.path.exists(temporary):
            os.unlink(temporary)
        raise


def report(results: list[Result]) -> list[str]:
    """What --check prints: each stale copy, then the command that writes it."""
    stale = [f"{r.path}: {', '.join(r.changed)} differ from {CATALOGUE}" for r in results if r.changed]
    return stale + [f"Run `{COMMAND}`."] if stale else []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("--check", action="store_true", help="exit 1 naming each copy that differs")
    parser.add_argument("--steps", action="store_true", help="print what adding a model takes, in order")
    args = parser.parse_args(argv)
    if args.steps:
        for number, step in enumerate(STEPS, 1):
            print(f"{number}. {step}")
        return 0
    try:
        results = plan()
    except CatalogueError as error:
        print(f"Nothing was written: {error}", file=sys.stderr)
        return 2
    stale = [result for result in results if result.changed]
    if args.check:
        for line in report(results):
            print(line)
        return 1 if stale else 0
    for result in stale:
        write(ROOT / result.path, result.data)
        print(f"wrote {result.path} ({', '.join(result.changed)})")
    if not stale:
        print(f"Every copy already matches {CATALOGUE}; nothing to write.")
    # llms-full.txt copies the guide; its own writer refreshes it every time,
    # so a rerun after an interrupted one leaves it current too.
    status = subprocess.run([sys.executable, str(ROOT / "ops" / "gen_llms_txt.py")], cwd=ROOT).returncode
    if any(result.path == CONSOLE for result in stale):
        for step in CONSOLE_STEPS:
            print(f"Then: {step}")
    if stale:
        print(f"A new model or default is also named in copies kept by hand: `{COMMAND} --steps` lists everything "
              "adding a model takes, and tests/test_extractor_model_lists.py names each copy still stale.")
    return status


if __name__ == "__main__":
    raise SystemExit(main())
