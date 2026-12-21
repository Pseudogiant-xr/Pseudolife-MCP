#!/usr/bin/env python3
"""Write every copy of the extractor modes and dreamer models from
ops/extractor_catalogue.toml, the one list a person edits.

    python ops/gen_extractor_catalogue.py          # rewrite the copies
    python ops/gen_extractor_catalogue.py --check  # exit 1 naming each stale copy

Each copy is a region of a file this script owns and the rest of the file
stays as written:

- a block between two marker comments, `# >>> extractor catalogue: NAME >>>`
  and `# <<< extractor catalogue: NAME <<<` (`//` in TypeScript and Rust),
  in code;
- in prose, comments the user reads and files whose bytes are pinned
  elsewhere, a region found by the text around it, so that nothing is added:
  the installers' usage text (printed by --help), the autostart scripts'
  help, the dreaming guide's lists, the Python shims' /models lists, single
  default values and the Extractor panel's suggestions in the knob table.

Every region of every file is rendered and checked before the first write,
and a file is replaced whole, so a refusal leaves nothing half-written.
Writing also regenerates llms-full.txt (ops/gen_llms_txt.py), which copies
the guide. The Console bundle and the snapshots that name it, the knob
table's recorded echoes and pin, and the Python shims' contract snapshots
have their own writers: a write prints the steps its changes need, and
`--steps` prints everything adding a model takes, in order.

tests/test_extractor_model_lists.py runs the --check comparison, so a copy
edited by hand, or a catalogue edit without this script, fails it.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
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
MODE_ID = re.compile(r"[a-z][a-z-]*[a-z]")
# Text an installer prints inside a double-quoted string, where sh and
# PowerShell would expand or end on these. PowerShell also ends a double-
# quoted string at a typographic double quote (U+201C, U+201D, U+201E).
UNSAFE = re.compile('["$`\\\\\u201c\u201d\u201e]')
MARK = re.compile(r"^(?P<indent>[ \t]*)(?P<comment>#|//) (?P<dir>>>>|<<<) "
                  r"extractor catalogue: (?P<name>[a-z][a-z ]*[a-z]) (?P=dir)$")
KNOB = "memory.dream.extractor_model_override"


class CatalogueError(Exception):
    """The catalogue or a target file is not in a shape this script writes."""


# ── the catalogue ────────────────────────────────────────────────────────────


@dataclass(frozen=True)
class Family:
    key: str
    default: str
    decision: str
    shims_first: str | None
    models: tuple[dict, ...]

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
        """Both shims' /models lists."""
        return self.led_by(self.shims_first)

    def model(self, model_id: str) -> dict:
        return next(m for m in self.models if m["id"] == model_id)


@dataclass(frozen=True)
class Catalogue:
    modes: tuple[dict, ...]
    menu_order: tuple[str, ...]
    menu_enter: str
    usage_order: tuple[str, ...]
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
    _check_keys("[extractor]", extractor, {"menu_order", "menu_enter", "usage_order", "aliases", "mode"})
    modes = extractor["mode"]
    for index, mode in enumerate(modes):
        where = f"[[extractor.mode]] {index + 1}"
        _fields(where, mode, {"id", "menu", "usage_sh", "usage_ps", "guide_primary", "guide_sidecar"})
        if not MODE_ID.fullmatch(mode["id"]):
            raise CatalogueError(f"{where}: {mode['id']!r} is not a mode name")
        _unsafe(f"{where}.menu", mode["menu"])
        for key in ("guide_primary", "guide_sidecar"):
            if "|" in mode[key] or "\n" in mode[key]:
                raise CatalogueError(f"{where}.{key} must be one line without |")
    ids = [m["id"] for m in modes]
    if len(set(ids)) != len(ids):
        raise CatalogueError("[[extractor.mode]] names a mode twice")
    for key in ("menu_order", "usage_order"):
        if sorted(extractor[key]) != sorted(ids):
            raise CatalogueError(f"[extractor].{key} must name every mode once")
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
        _fields(f"[family.{key}]", {k: v for k, v in table.items() if k != "model"},
                {"default", "default_decision"}, {"shims_first"})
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
        family = Family(key, table["default"], table["default_decision"], table.get("shims_first"),
                        tuple(models))
        for field in ("default", "shims_first"):
            if table.get(field) is not None and table[field] not in family.ids:
                raise CatalogueError(f"[family.{key}].{field} {table[field]!r} is not one of its models")
        if family.default not in family.decision:
            raise CatalogueError(f"[family.{key}].default_decision does not name the default {family.default}")
        families[key] = family
    return Catalogue(tuple(modes), tuple(extractor["menu_order"]), extractor["menu_enter"],
                     tuple(extractor["usage_order"]), dict(aliases), families["claude"], families["openai"])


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


def fill(words: list[str], prefix: str, width: int) -> list[str]:
    return wrap(prefix, words, prefix, width)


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


def sh_model_menu(key: str) -> Callable[[Catalogue], list[str]]:
    def render(cat: Catalogue) -> list[str]:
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
    return render


def ps_model_menu(key: str) -> Callable[[Catalogue], list[str]]:
    def render(cat: Catalogue) -> list[str]:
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
    return render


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


def ps_validate_set(cat: Catalogue) -> list[str]:
    cont = " " * 17
    modes = [f'"{m}",' for m in ["", *cat.mode_ids]]
    return wrap("    [ValidateSet(", modes, cont, 90) + wrap(cont, _ps_items(list(cat.aliases), ")]"), cont, 90)


def usage(shell: str) -> Callable[[Catalogue], list[str]]:
    def render(cat: Catalogue) -> list[str]:
        out = []
        for mode in cat.usage_order:
            first, *rest = cat.mode(mode)[f"usage_{shell}"].split("\n")
            out.append(f"#   {mode.ljust(15)}  {first}")
            out += [f"#{' ' * 20}{line}" for line in rest]
        return out
    return render


def dreamer_rows(cat: Catalogue) -> list[str]:
    dump = lambda text: json.dumps(text, ensure_ascii=False)  # noqa: E731
    return [f"  {{ id: {dump(m['id'])}, label: {dump(m['label'])}, note: {dump(m['console'])} }},"
            for family in (cat.claude, cat.openai) for m in family.models]


def rust_ids(key: str) -> Callable[[Catalogue], list[str]]:
    return lambda cat: [f'                "{model}",' for model in cat.family(key).shims_order]


def rust_modes(cat: Catalogue) -> list[str]:
    return ([f"const MODES: [&str; {len(cat.modes)}] = ["] + [f'    "{m}",' for m in cat.mode_ids]
            + ["];"])


def guide_table(cat: Catalogue) -> list[str]:
    return [f"| `{m['id']}` | {m['guide_primary']} | {m['guide_sidecar']} |" for m in cat.modes]


def guide_models(cat: Catalogue) -> list[str]:
    out = []
    for family, heading in ((cat.claude, "Claude"), (cat.openai, "OpenAI")):
        out.append(f"- {heading}:")
        for model in family.installer_order:
            first, *rest = family.model(model)["guide"].split("\n")
            out.append(f"  - `{model}`: {first}")
            out += [f"    {line}" for line in rest]
    return out


def autostart_run(key: str) -> Callable[[Catalogue], str]:
    def render(cat: Catalogue) -> str:
        family = cat.family(key)
        return ", ".join(m + (" (default)" if m == family.default else "") for m in family.installer_order)
    return render


def guide_console_run(key: str) -> Callable[[Catalogue], str]:
    return lambda cat: " / ".join(f"`{m}`" for m in cat.family(key).ids)


def guide_other_models(key: str) -> Callable[[Catalogue], str]:
    def render(cat: Catalogue) -> str:
        family = cat.family(key)
        return " / ".join(m for m in family.ids if m != family.default)
    return render


def _gpt_parts(model_id: str) -> tuple[str, str]:
    """gpt-5.6-terra: ("5.6", "Terra"), as the prose summaries name it."""
    match = re.fullmatch(r"gpt-(?P<version>\d+(?:\.\d+)*)-(?P<name>[a-z]+)", model_id)
    if not match:
        raise CatalogueError(
            f"{model_id} is not gpt-<version>-<name>, the shape the guide's GPT menu summary and README's "
            "GPT versions are written from; extend _gpt_parts in ops/gen_extractor_catalogue.py")
    return match["version"], match["name"].capitalize()


def gpt_menu_summary(cat: Catalogue) -> str:
    """GPT-5.6 Terra / Sol / Luna, GPT-6 Sol / Luna, GPT-6.1 Sol: the menu's
    order, with neighbours of one version grouped, so the summary names the
    models exactly as the menu offers them."""
    groups: list[tuple[str, list[str]]] = []
    for model in cat.openai.installer_order:
        version, name = _gpt_parts(model)
        if groups and groups[-1][0] == version:
            groups[-1][1].append(name)
        else:
            groups.append((version, [name]))
    return ", ".join(f"GPT-{version} " + " / ".join(names) for version, names in groups)


def gpt_versions(cat: Catalogue) -> str:
    """GPT-5.6, GPT-6 or GPT-6.1"""
    versions = [f"GPT-{v}" for v in dict.fromkeys(_gpt_parts(m)[0] for m in cat.openai.installer_order)]
    return versions[0] if len(versions) == 1 else ", ".join(versions[:-1]) + " or " + versions[-1]


def usage_lines(cat: Catalogue) -> str:
    """A usage mode entry (its name, then the two-space gap) or one of its
    continuation lines (exactly 20 spaces in)."""
    return r"^#   (?:" + "|".join(map(re.escape, cat.mode_ids)) + r") {2,}\S|^# {20}\S"


def guide_list_lines(cat: Catalogue) -> str:
    ids = "|".join(map(re.escape, cat.claude.ids + cat.openai.ids))
    return rf"^(?:- (?:Claude|OpenAI):$|  - `(?:{ids})`: |    \S)"


def guide_table_rows(cat: Catalogue) -> str:
    return r"^\| `(?:" + "|".join(map(re.escape, cat.mode_ids)) + r")` \|"


# ── regions ──────────────────────────────────────────────────────────────────


def _one(path: str, name: str, matches: list) -> object:
    if len(matches) != 1:
        raise CatalogueError(
            f"{path}: the {name} region was found {len(matches)} times, not once. Restore it (its markers, or "
            f"the text it is found by); if that text was reworded on purpose, update the {name} region of "
            f"{path} in FILES in ops/gen_extractor_catalogue.py")
    return matches[0]


@dataclass(frozen=True)
class Marked:
    """Whole lines between `<comment> >>> extractor catalogue: NAME >>>` and
    its `<<<` twin."""
    name: str
    comment: str
    render: Callable[[Catalogue], list[str]]

    def span(self, path: str, lines: list[str]) -> tuple[int, int]:
        begin = [i for i, line in enumerate(lines)
                 if (m := MARK.match(line)) and m["name"] == self.name and m["dir"] == ">>>"]
        end = [i for i, line in enumerate(lines)
               if (m := MARK.match(line)) and m["name"] == self.name and m["dir"] == "<<<"]
        start, stop = _one(path, self.name, begin), _one(path, f"{self.name} end", end)
        if stop < start:
            raise CatalogueError(f"{path}: the {self.name} end marker comes before its start")
        for index in (start, stop):
            if MARK.match(lines[index])["comment"] != self.comment:
                raise CatalogueError(f"{path}: the {self.name} marker must be a {self.comment} comment")
        return start + 1, stop

    def apply(self, path: str, lines: list[str], cat: Catalogue) -> list[str]:
        start, stop = self.span(path, lines)
        return lines[:start] + self.render(cat) + lines[stop:]


@dataclass(frozen=True)
class Lines:
    """Whole lines after the one line `anchor` matches (`skip` lines on),
    up to the first line `stop` matches (a blank line when stop is "").

    A list split from its region (by a blank line, or by a moved boundary)
    would survive a regeneration as a second, stale copy, so this refuses
    before anything is written: within the region's `scope` (its Markdown
    section, or the comment block around it), a line `owns` matches
    anywhere outside the region, or a line `follows` matches straight after
    it (blank lines aside, or after another such line). Text elsewhere that
    merely looks like a list line is left alone."""
    name: str
    anchor: str
    skip: int
    stop: str
    render: Callable[[Catalogue], list[str]]
    scope: str  # "section" or "comments"
    owns: Callable[[Catalogue], str] | None = None
    follows: Callable[[Catalogue], str] | None = None

    def span(self, path: str, lines: list[str]) -> tuple[int, int]:
        anchor = _one(path, self.name, [i for i, line in enumerate(lines) if re.search(self.anchor, line)])
        start = anchor + self.skip
        for index in range(start, len(lines)):
            if (not lines[index].strip()) if not self.stop else re.search(self.stop, lines[index]):
                return start, index
        raise CatalogueError(f"{path}: the {self.name} region has no end")

    def bounds(self, lines: list[str], start: int, stop: int) -> tuple[int, int]:
        if self.scope == "section":
            heading = lambda i: lines[i].startswith("## ")  # noqa: E731
            low = next((i for i in range(start - 1, -1, -1) if heading(i)), 0)
            high = next((i for i in range(stop, len(lines)) if heading(i)), len(lines))
        else:
            low, high = start, stop
            while low > 0 and lines[low - 1].startswith("#"):
                low -= 1
            while high < len(lines) and lines[high].startswith("#"):
                high += 1
        return low, high

    def strays(self, lines: list[str], start: int, stop: int, cat: Catalogue) -> list[int]:
        low, high = self.bounds(lines, start, stop)
        found = []
        if self.owns:
            owned = re.compile(self.owns(cat))
            found += [i for i in range(low, high) if not start <= i < stop and owned.search(lines[i])]
        if self.follows:
            follows = re.compile(self.follows(cat))
            index = stop
            while index < high and (not lines[index].strip() or follows.search(lines[index])):
                if lines[index].strip():
                    found.append(index)
                index += 1
        return sorted(set(found))

    def apply(self, path: str, lines: list[str], cat: Catalogue) -> list[str]:
        start, stop = self.span(path, lines)
        strays = self.strays(lines, start, stop, cat)
        if strays:
            raise CatalogueError(
                f"{path}:{strays[0] + 1}: a line of the {self.name} region stands apart from it (split by a "
                f"blank line or a moved boundary); join it to the region or delete it, then run `{COMMAND}`")
        return lines[:start] + self.render(cat) + lines[stop:]


@dataclass(frozen=True)
class Run:
    """A list written into prose: `pattern` (groups run and tail) over the
    paragraph that starts on the one line `anchor` matches, its lines joined
    by single spaces. The lines from the run's first to the tail's last are
    refilled at `width` after `prefix` (`first` on the anchor's line, when
    it differs, as in a numbered item), or the run is replaced in place when
    width is None, on one line, so text around the run keeps its words."""
    name: str
    prefix: str
    anchor: str
    pattern: str
    render: Callable[[Catalogue], str]
    width: int | None
    first: str | None = None

    @property
    def head(self) -> str:
        return self.prefix if self.first is None else self.first

    def span(self, path: str, lines: list[str]) -> tuple[int, int, re.Match, list[str]]:
        start = _one(path, self.name, [i for i, line in enumerate(lines) if re.search(self.anchor, line)])
        stop = start + 1
        while (self.width and stop < len(lines) and lines[stop].startswith(self.prefix)
               and lines[stop][len(self.prefix):].strip()):
            stop += 1
        contents = [lines[start][len(self.head):]] + [line[len(self.prefix):] for line in lines[start + 1:stop]]
        if not lines[start].startswith(self.head) or self.width and any(
                "  " in text or text != text.strip() for text in contents):
            # A refilled paragraph's soft breaks become single spaces.
            raise CatalogueError(f"{path}: the {self.name} paragraph is not single-spaced text after {self.prefix!r}")
        joined = " ".join(contents)
        match = _one(path, self.name, list(re.finditer(self.pattern, joined)))
        ends, offset = [], 0
        for text in contents:
            offset += len(text) + 1
            ends.append(offset)
        first = next(i for i, end in enumerate(ends) if match.start("run") < end)
        last = next(i for i, end in enumerate(ends) if match.end("tail") <= end)
        if first != 0:
            raise CatalogueError(f"{path}: the {self.name} list must start on the line its anchor finds")
        return start, start + last + 1, match, contents

    def apply(self, path: str, lines: list[str], cat: Catalogue) -> list[str]:
        start, stop, match, contents = self.span(path, lines)
        region = " ".join(contents[:stop - start])
        text = region[:match.start("run")] + self.render(cat) + region[match.end("run"):]
        if self.width is None:
            if stop - start != 1:
                raise CatalogueError(f"{path}: the {self.name} list must stay on one line")
            new = [self.head + text]
        else:
            new = wrap(self.head, text.split(" "), self.prefix, self.width)
        return lines[:start] + new + lines[stop:]


@dataclass(frozen=True)
class Value:
    """The `v` group of `pattern`, which matches exactly once."""
    name: str
    pattern: str
    render: Callable[[Catalogue], str]

    def apply(self, path: str, lines: list[str], cat: Catalogue) -> list[str]:
        text = "\n".join(lines)
        match = _one(path, self.name, list(re.finditer(self.pattern, text, re.M | re.S)))
        return (text[:match.start("v")] + self.render(cat) + text[match.end("v"):]).split("\n")


@dataclass(frozen=True)
class ShimList:
    """A Python shim's /models literal: `cli.model`, the listed models, then
    "extractor" and "bench". Its bytes are pinned by the contract snapshots
    (rust/extractor_harness), so it is compared as a sequence of ids and
    rewritten, refilled at 99 columns, only when the sequence differs."""
    name: str
    key: str
    PATTERN = (r'(?m)^(?P<indent> +)cli\.model,(?P<ids>(?:\s*"[^"\n]+",)*)'
               r'\s*"extractor",\s*"bench"\]\)\]\}\)$')

    def ids(self, path: str, text: str) -> tuple[re.Match, list[str]]:
        match = _one(path, self.name, list(re.finditer(self.PATTERN, text)))
        return match, re.findall(r'"([^"]+)"', match["ids"])

    def apply(self, path: str, lines: list[str], cat: Catalogue) -> list[str]:
        text = "\n".join(lines)
        match, ids = self.ids(path, text)
        want = cat.family(self.key).shims_order
        if ids == want:
            return lines
        tokens = ["cli.model,"] + [f'"{m}",' for m in want] + ['"extractor", "bench"])]})']
        new = "\n".join(wrap(match["indent"], tokens, match["indent"], 99))
        return (text[:match.start()] + new + text[match.end():]).split("\n")


@dataclass(frozen=True)
class Suggestions:
    """The Extractor panel's suggestions: the knob table's own entry for the
    dreamer override, never the recorded echoes later in the file, which
    config_io::tests::record_config_knobs writes."""
    name: str = "panel suggestions"

    def apply(self, path: str, lines: list[str], cat: Catalogue) -> list[str]:
        text = "\n".join(lines)
        try:
            table = json.loads(text)
        except ValueError as error:
            raise CatalogueError(f"{path}: {error}") from error
        if json.dumps(table, indent=1, ensure_ascii=False) + "\n" != text:
            raise CatalogueError(f"{path} is not in the recorder's JSON layout (indent 1)")
        _one(path, self.name, [k for k in table["knobs"] if k["item"]["path"] == KNOB])["item"]["suggestions"] = (
            cat.claude.ids + cat.openai.ids)
        return (json.dumps(table, indent=1, ensure_ascii=False) + "\n").split("\n")


AUTOSTART_RUN = (r"(?P<lead>(?:Claude|OpenAI) models: )"
                 r"(?P<run>[\w.-]+(?: \(default\))?(?:, [\w.-]+(?: \(default\))?)*)(?P<tail> \(the list)")
GUIDE_RUN = r"(?P<run>`[\w.-]+`(?: / `[\w.-]+`)*)"

FILES: dict[str, tuple] = {
    "ops/install-native.sh": (
        Lines("usage", r'^# docs/guide/dreaming\.md, "Extractor modes and dreamer models"\):$', 1,
              r"^# The earlier spellings", usage("sh"), "comments", owns=usage_lines),
        Marked("lists", "#", sh_lists),
        Marked("aliases", "#", sh_aliases),
        Marked("mode menu", "#", sh_mode_menu),
        Marked("claude menu", "#", sh_model_menu("claude")),
        Marked("openai menu", "#", sh_model_menu("openai")),
    ),
    "ops/install-native.ps1": (
        Lines("header", r'^# docs/guide/dreaming\.md, "Extractor modes and dreamer models"\):$', 1,
              r"^# The earlier spellings", usage("ps"), "comments", owns=usage_lines),
        Marked("validate set", "#", ps_validate_set),
        Marked("lists", "#", ps_lists),
        Marked("aliases", "#", ps_aliases),
        Marked("mode menu", "#", ps_mode_menu),
        Marked("claude menu", "#", ps_model_menu("claude")),
        Marked("openai menu", "#", ps_model_menu("openai")),
    ),
    "ops/install.ps1": (Marked("validate set", "#", ps_validate_set),),
    "ops/install-shim-autostart.sh": (
        Run("help", "#   ", r"^#   Claude models: ", AUTOSTART_RUN, autostart_run("claude"), 81),
        Value("default", r'^MODEL="(?P<v>[^"\n]+)"$', lambda cat: cat.claude.default),
        Value("empty --model", r'^\[ -n "\$MODEL" \] \|\| MODEL="(?P<v>[^"\n]+)"$', lambda cat: cat.claude.default),
    ),
    "ops/install-shim-autostart.ps1": (
        Run("help", "#   ", r"^#   Claude models: ", AUTOSTART_RUN, autostart_run("claude"), 81),
        Value("default", r'\[string\]\$Model = "(?P<v>[^"\n]+)",$', lambda cat: cat.claude.default),
    ),
    "ops/install-codex-shim-autostart.sh": (
        Run("help", "#   ", r"^#   OpenAI models: ", AUTOSTART_RUN, autostart_run("openai"), 81),
        Value("default", r'^MODEL="(?P<v>[^"\n]+)"$', lambda cat: cat.openai.default),
        Value("empty --model", r'^\[ -n "\$MODEL" \] \|\| MODEL="(?P<v>[^"\n]+)"$', lambda cat: cat.openai.default),
    ),
    "ops/install-codex-shim-autostart.ps1": (
        Run("help", "#   ", r"^#   OpenAI models: ", AUTOSTART_RUN, autostart_run("openai"), 81),
        Value("default", r'\[string\]\$Model = "(?P<v>[^"\n]+)",$', lambda cat: cat.openai.default),
    ),
    "ops/shim_autostart.py": (
        Value("claude default", r'"installer": "ops/install-shim-autostart",\s*"defaults": \{[^}]*?"model": "(?P<v>[^"\n]+)"',
              lambda cat: cat.claude.default),
        Value("codex default", r'"installer": "ops/install-codex-shim-autostart",\s*"defaults": \{[^}]*?"model": "(?P<v>[^"\n]+)"',
              lambda cat: cat.openai.default),
    ),
    "ops/.env.example": (
        Value("claude default", r"^#PSEUDOLIFE_CLAUDE_SHIM_MODEL=(?P<v>\S+)$", lambda cat: cat.claude.default),
        Value("codex default", r"^#PSEUDOLIFE_CODEX_SHIM_MODEL=(?P<v>\S+)$", lambda cat: cat.openai.default),
    ),
    "docs/guide/dreaming.md": (
        Lines("mode table", r"^\| Mode \| Primary extractor \| Bundled sidecar \|$", 2, "", guide_table,
              "section", follows=guide_table_rows),
        Lines("models", r"^- Claude:$", 0, "", guide_models, "section", follows=guide_list_lines),
        Value("claude default", r"\(default dreamer model `(?P<v>[^`\n]+)`\)", lambda cat: cat.claude.default),
        Value("codex default", r"serving `(?P<v>gpt-[^`\n]+)` by\s+default", lambda cat: cat.openai.default),
        Run("claude console list", "   ", r"^   between `claude-", r"(?P<lead>between )" + GUIDE_RUN + r"(?P<tail> \(or any)",
            guide_console_run("claude"), 76),
        Run("codex --model list", "", r"# --model gpt-", r"(?P<lead># --model )(?P<run>[\w.-]+(?: / [\w.-]+)*)"
            r"(?P<tail> to change the default)", guide_other_models("openai"), None),
        Run("openai console list", "", r"card switches between `gpt-", r"(?P<lead>switches between )" + GUIDE_RUN
            + r"(?P<tail> live, exactly)", guide_console_run("openai"), 76),
        Run("gpt menu summary", "   ", r"^1\. It prompts for the GPT dreamer \(",
            r"(?P<lead>GPT dreamer \()(?P<run>GPT-[\d.]+ [A-Z][a-z]*(?: / [A-Z][a-z]*)*"
            r"(?:, GPT-[\d.]+ [A-Z][a-z]*(?: / [A-Z][a-z]*)*)*)(?P<tail>\)\.)", gpt_menu_summary, 76, "1. "),
    ),
    "README.md": (
        Run("gpt versions", "  ", r"ChatGPT plan: GPT-",
            r"(?P<lead>ChatGPT plan: )(?P<run>GPT-[\d.]+(?:, GPT-[\d.]+)*(?: or GPT-[\d.]+)?)(?P<tail> \(`gpt-)",
            gpt_versions, 76),
        Value("codex default", r"\(`(?P<v>gpt-[^`\n]+)` by default\)", lambda cat: cat.openai.default),
    ),
    "docs/atlas/atlas.json": (
        Value("codex default", r"Serves (?P<v>gpt-[^ \n]+) by default", lambda cat: cat.openai.default),
    ),
    "frontend/src/lib/dreamer.ts": (Marked("dreamer models", "//", dreamer_rows),),
    "rust/daemon/harness/goldens/config-knobs.json": (Suggestions(),),
    "evals/claude_shim.py": (ShimList("/models", "claude"),),
    "evals/codex_shim.py": (
        ShimList("/models", "openai"),
        Value("default", r'add_argument\("--model", default="(?P<v>[^"\n]+)"\)', lambda cat: cat.openai.default),
        Value("usage", r"\[--model (?P<v>gpt-[^\]\n]+)\]", lambda cat: cat.openai.default),
        Value("docstring", r"serving (?P<v>GPT-[\d.]+) via", lambda cat: "GPT-" + _gpt_parts(cat.openai.default)[0]),
    ),
    "rust/shim/src/extractor_shim/config.rs": (
        Marked("claude shim models", "//", rust_ids("claude")),
        Marked("openai shim models", "//", rust_ids("openai")),
        Value("managed claude default", r'Kind::Claude if managed => "(?P<v>[^"\n]+)",', lambda cat: cat.claude.default),
        Value("codex default", r'Kind::Codex => "(?P<v>[^"\n]+)",', lambda cat: cat.openai.default),
    ),
    "rust/shim/src/cli/installer/state.rs": (Marked("installer modes", "//", rust_modes),),
}

# What adding a model costs, in order: the catalogue edit, this script, then
# each build and re-record with its own writer and the machine it needs, then
# the knob table's pin. `--steps` prints them all; a write prints the ones its
# changes need, in the same words. (source, text): a step after this script
# applies when its source file changed.
STEPS: tuple[tuple[tuple[str, ...], str], ...] = (
    ((), "Edit ops/extractor_catalogue.toml: add the model at the end of its family, as an option "
         "(a family's default changes only after a measured extraction-ladder run)."),
    ((), f"Run `{COMMAND}` (Python 3.11 or newer, any machine): it rewrites every copy and llms-full.txt."),
    (("frontend/src/lib/dreamer.ts",),
     "Rebuild the Console: `npm --prefix frontend ci && npm --prefix frontend run build` (Node 22.12 or "
     "newer, any machine), and commit frontend/dist."),
    (("frontend/src/lib/dreamer.ts",),
     "Re-record the static-build snapshots, which name the new bundle: `python rust/daemon/harness/run.py "
     "golden --rust-bin <pseudolife-daemon> --only static-build --record-candidate --write`, once on Linux "
     "for static-build-linux.json (a Linux dev box) and once on Windows for static-build-windows.json (the "
     "Windows dev VM)."),
    (("rust/daemon/harness/goldens/config-knobs.json",),
     "Re-record the knob table's echoes as the deliberate update rust/daemon/README.md describes: from "
     "rust/ on a dev machine, run `cargo test -p pseudolife-daemon --bin pseudolife-daemon "
     "config_io::tests::record_config_knobs -- --exact` with the write opt-in that README names, outside CI "
     "and Nextest, then run it again without the opt-in to check it."),
    (("evals/claude_shim.py", "evals/codex_shim.py"),
     "Re-record the Python shims' contract snapshots: `python rust/extractor_harness/run.py --binary "
     "<native client> --stub-exe <harness stub> --suite contract --record-goldens`, once on Linux for "
     "contract.linux.json (a Linux dev box) and once on Windows for contract.windows.json (the Windows "
     "dev VM)."),
    (("rust/daemon/harness/goldens/config-knobs.json",),
     "Review the knob table's diff, then set the sha256 pin in "
     "rust/daemon/harness/test_config_knobs_golden.py by hand to the hash its failure names."),
)


def steps(changed: set[str] | None = None) -> list[str]:
    """Every step of an addition, or the ones after this script that the
    changed files need."""
    if changed is None:
        return [text for _, text in STEPS]
    return [text for sources, text in STEPS if set(sources) & changed]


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


def check_markers(path: str, lines: list[str]) -> None:
    """Every catalogue marker in the file is one this script owns there,
    well formed, and outside the usage text --help prints."""
    known = {region.name for region in FILES[path] if isinstance(region, Marked)}
    seen: dict[tuple[str, str], int] = {}
    usage = [i for i, line in enumerate(lines) if line in ("# >>> usage >>>", "# <<< usage <<<")]
    for index, line in enumerate(lines):
        if "extractor catalogue:" not in line:
            continue
        match = MARK.match(line)
        if not match:
            raise CatalogueError(f"{path}:{index + 1}: a malformed extractor catalogue marker")
        if match["name"] not in known:
            raise CatalogueError(f"{path}:{index + 1}: no extractor catalogue region is named {match['name']!r}")
        if len(usage) == 2 and usage[0] < index < usage[1]:
            raise CatalogueError(f"{path}:{index + 1}: a marker inside the usage text --help prints")
        key = (match["name"], match["dir"])
        if key in seen:
            raise CatalogueError(f"{path}:{index + 1}: a second {match['dir']} {match['name']} marker")
        seen[key] = index
    spans = sorted((seen.get((name, ">>>"), -1), seen.get((name, "<<<"), -1)) for name in known)
    for (_, end), (start, _) in zip(spans, spans[1:]):
        if start < end:
            raise CatalogueError(f"{path}: extractor catalogue regions overlap")


def render(path: str, lines: list[str], cat: Catalogue) -> tuple[list[str], list[str]]:
    """The file's lines with every region rendered, and the names of the
    regions that changed."""
    check_markers(path, lines)
    changed = []
    for region in FILES[path]:
        new = region.apply(path, lines, cat)
        if new != lines:
            changed.append(region.name)
        lines = new
    return lines, changed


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
        for number, step in enumerate(steps(), 1):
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
    for number, step in enumerate(steps({r.path for r in stale}), 1):
        print(f"Then {number}. {step}")
    return status


if __name__ == "__main__":
    raise SystemExit(main())
