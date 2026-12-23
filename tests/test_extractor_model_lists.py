"""One list of extractor modes and dreamer models, wherever it is written.

ops/extractor_catalogue.toml holds the dreamer models of each CLI shim
family, each family's default with its decision, and the extractor modes
with their aliases. A model release added in one place only would leave an
installer refusing a model the guide offers, or the reverse, so this test
fails while any copy differs from the catalogue. There are two kinds:

- a marked copy, which ops/gen_extractor_catalogue.py writes between its own
  marker comments: compared byte for byte, and read back in its order by a
  reader written here, so a script that renders the wrong thing cannot agree
  with itself;
- a copy kept by hand (gen.HAND: prose, --help text, JSON, files whose bytes
  are pinned): a reader finds exactly that text and compares its ids, or the
  default it names, in any order and wording.

Every reader has text it must not mistake for its own (beside), and every
list kept by hand the edit a person makes for a new model (add). The tests about
behaviour stay: each menu number picks the name it shows, the old mode names
survive only as aliases, and each family's default is the recorded decision.
"""
from __future__ import annotations

import ast
import dataclasses
import functools
import importlib.util
import json
from pathlib import Path
import re
import sys
from typing import Callable

import pytest

ROOT = Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location("gen_extractor_catalogue",
                                               ROOT / "ops" / "gen_extractor_catalogue.py")
gen = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = gen
_spec.loader.exec_module(gen)

CAT = gen.load()
COMMAND = "python ops/gen_extractor_catalogue.py"
MODEL = r"(?:claude|gpt)-[a-z0-9][a-z0-9.-]*[a-z0-9]"
# Spelled out here, so a search for tests that name a changed file finds this one.
SH, PS = "ops/install-native.sh", "ops/install-native.ps1"
GUIDE = "docs/guide/dreaming.md"
CONSOLE = "frontend/src/lib/dreamer.ts"
KNOBS = "rust/daemon/harness/goldens/config-knobs.json"
NATIVE = "rust/shim/src/extractor_shim/config.rs"
DAEMON = "rust/daemon/src/dream/served.rs"
AUTOSTART = {"claude": "ops/install-shim-autostart", "openai": "ops/install-codex-shim-autostart"}


@functools.lru_cache(maxsize=None)
def _read(rel: str) -> str:
    return "\n".join(gen.Text.read(ROOT / rel).lines)


# ── what the catalogue wants, worked out here ────────────────────────────────


def _default_first(family) -> list[str]:
    return [family.default] + [m["id"] for m in family.models if m["id"] != family.default]


def _shims_order(family) -> list[str]:
    first = family.shims_first or family.models[0]["id"]
    return [first] + [m["id"] for m in family.models if m["id"] != first]


def _modes(cat) -> list[str]:
    return [m["id"] for m in cat.modes]


def _parts(model: str) -> list[str]:
    """gpt-5.6-terra: gpt, 5.6, terra."""
    return model.split("-", 2)


# ── readers ──────────────────────────────────────────────────────────────────


class NotFound(LookupError):
    """The text a reader checks is not there exactly once."""


def _match(pattern: str, text: str) -> re.Match:
    found = list(re.finditer(pattern, text))
    if len(found) != 1:
        raise NotFound(f"{pattern!r} matches {len(found)} times, not once")
    return found[0]


def _only(pattern: str, text: str) -> str:
    return _match(pattern, text)[1]


# Backticked ids one after another, however a person separates them.
RUN = r"(`[^`\s]+`(?:(?:\s*(?:/|,|or\b|and\b))+\s*`[^`\s]+`)*)"


def _ids(text: str) -> list[str]:
    return re.findall(MODEL, text)


def _words(text: str) -> list[str]:
    """What stands between the separators of a hand-kept list, all of it: a
    mistyped id or a stray separator is left over and matches nothing."""
    return [word.strip("`") for word in re.split(r"\s*/\s*|,\s+(?:(?:or|and)\s+)?|\s+(?:or|and)\s+", text)]


def _in_block(name: str, text: str) -> Callable[[str], str]:
    """`only` for one marked copy: the group of the one match that overlaps
    the block between its markers. The pattern still names the code or
    heading around the block, so a pair of markers moved to another list is
    seen, and the same words elsewhere in the file are not."""
    begin, end = ([m for m in re.finditer(rf"(?m)^\s*(?:#|//|<!--) {side} extractor catalogue: {name} {side}", text)]
                  for side in (">>>", "<<<"))
    if len(begin) != 1 or len(end) != 1:
        raise NotFound(f"its markers stand {len(begin)} and {len(end)} times, not once")

    def only(pattern: str) -> str:
        found = [m[1] for m in re.finditer(pattern, text) if m.start() < end[0].start() and m.end() > begin[0].end()]
        if len(found) != 1:
            raise NotFound(f"{pattern!r} matches {len(found)} times at its markers, not once")
        return found[0]
    return only


def _sh_lists(only) -> list[str]:
    return [name for variable in ("EXTRACTOR_MODES", "CLAUDE_MODELS", "OPENAI_MODELS")
            for name in only(rf'(?m)^{variable}="([^"]*)"$').split()]


def _ps_lists(only) -> list[str]:
    return [name for variable in ("extractorModes", "claudeModels", "openaiModels")
            for name in re.findall(r'"([^"]+)"', only(rf"(?m)^\${variable} = @\(([^)]*)\)$"))]


def _menu(question: str) -> Callable:
    """The names a menu offers, in order, then the non-interactive choice."""
    def read(only) -> list[str]:
        block = only(rf'(?s)"{question}((?:(?!"Which ).)*?\n(?:fi|\}})\n)')
        return (re.findall(r'(?m)^\s*(?:echo|Write-Host) "  \d+\) ([\w.-]+)', block)
                + re.findall(r'else(?: \{)?\n\s*(?:\$Model = "|MODEL=)([\w.-]+)', block))
    return read


def _validate_set(only) -> list[str]:
    return re.findall(r'"([a-z-]*)"', only(r"\[ValidateSet\(([^)]*)\)\]\n(?: *#[^\n]*\n)*? *\[string\]\$Extractor\b"))


def _autostart_help(label: str) -> Callable:
    """The listed ids, then the one marked (default). The comment is unwrapped
    first, so where its lines break does not matter."""
    def read(only) -> list[str]:
        unwrapped = " ".join(only(r">>>\n((?:#   .*\n)+)# <<<").replace("\n#   ", " ").split())
        listed = _only(rf"^# {label} models: ((?:[^(]|\(default\))+)\((?!default)", unwrapped)
        return _ids(listed) + re.findall(rf"({MODEL}) \(default\)", listed)
    return read


GUIDE_BLOCK = r"(?s)-->\n((?:(?!<!--).)*)<!--"


def _guide_models(only) -> list[str]:
    """Each heading and its entries, then the entries that say `the default`.
    An id named inside another entry's prose is not an entry."""
    block = only(GUIDE_BLOCK)
    return (re.findall(r"(?m)^(?:- |  - `)([\w.-]+)`?:", block)
            + re.findall(rf"(?m)^  - `({MODEL})`: the default\b", block))


def _suggestions(table: dict) -> list[str]:
    items = [k["item"] for k in table["knobs"] if k["item"]["path"] == "memory.dream.extractor_model_override"]
    if len(items) != 1:
        raise NotFound(f"memory.dream.extractor_model_override is a knob {len(items)} times, not once")
    return [name for name in items[0]["suggestions"] if re.fullmatch(MODEL, name)]


def _atlas_default(atlas: dict) -> list[str]:
    lines = [line for node in atlas["nodes"] if node.get("p") == "evals/codex_shim.py" for line in node["d"]]
    return [_only(r"(?m)^Serves (\S+) by default", "\n".join(lines))]


def _calls(text: str, name: str) -> list[ast.Call]:
    return [node for node in ast.walk(ast.parse(text)) if isinstance(node, ast.Call)
            and isinstance(node.func, ast.Attribute) and node.func.attr == name]


def _shim_models(text: str) -> list[str]:
    """The Python shims' /models: dict.fromkeys([cli.model, "...", ...]), all
    of it after the launch model."""
    lists = [call.args[0].elts for call in _calls(text, "fromkeys") if call.args
             and isinstance(call.args[0], ast.List) and ast.unparse(call.args[0].elts[0]) == "cli.model"]
    if len(lists) != 1:
        raise NotFound(f"dict.fromkeys([cli.model, ...]) stands {len(lists)} times, not once")
    return [e.value if isinstance(e, ast.Constant) else ast.unparse(e) for e in lists[0][1:]]


def _flag_default(text: str) -> list[str]:
    found = [keyword.value.value for call in _calls(text, "add_argument")
             if ast.unparse(call.args[0]) == "'--model'" for keyword in call.keywords if keyword.arg == "default"]
    if len(found) != 1:
        raise NotFound(f"--model has {len(found)} defaults, not one")
    return found


def _table(name: str, rows: Callable) -> Callable[[str], list]:
    """A dict literal a Python shim assigns to `name`, as rows."""
    def read(text: str) -> list:
        values = [node.value for node in ast.parse(text).body if isinstance(node, ast.Assign)
                  and ast.unparse(node.targets[0]) == name]
        if len(values) != 1:
            raise NotFound(f"{name} is assigned {len(values)} times, not once")
        return rows(ast.literal_eval(values[0]))
    return read


def _kind_default(kind: str) -> Callable[[str], list[str]]:
    def read(text: str) -> list[str]:
        values = [node.value for node in ast.parse(text).body if isinstance(node, (ast.Assign, ast.AnnAssign))
                  and "KINDS" in ast.unparse(node).split("=")[0]]
        if len(values) != 1:
            raise NotFound(f"KINDS is assigned {len(values)} times, not once")
        return [ast.literal_eval(values[0])[kind]["defaults"]["model"]]
    return read


def _gpt_summary(listed: str) -> list[str]:
    """GPT-5.6 Terra / Sol, GPT-7: gpt-5.6-terra, gpt-5.6-sol, gpt-7."""
    out = []
    for group in " ".join(listed.split()).split(", "):
        version, _, names = group.partition(" ")
        out += [f"{version} {name}".strip().lower().replace(" ", "-") for name in names.split(" / ")]
    return out


def _usage_modes(listed: str) -> list[str]:
    """A name, two spaces or more, its description. Another line that starts
    with a mode is prose."""
    return re.findall(r"(?m)^#   ([a-z][a-z-]*[a-z]) {2,}\S", listed)


def _one(pattern: str) -> Callable[[str], list[str]]:
    return lambda text: [_only(pattern, text)]


def _line(pattern: str) -> Callable:
    return lambda only: [only(pattern)]


# ── the marked copies, each read back in its order ───────────────────────────

claude, openai = (lambda cat: cat.claude), (lambda cat: cat.openai)


def _retired_want(cat) -> list[tuple[str, str, str]]:
    """Each retired id, its successor and the date as the messages say it."""
    months = ("January February March April May June July August September October November December").split()
    said = lambda y, m, d: f"{int(d)} {months[int(m) - 1]} {y}"  # noqa: E731
    return [(gone["id"], gone["successor"], said(*gone["retired_on"].split("-")))
            for family in (cat.claude, cat.openai) for gone in family.retired]


def _efforts_want(cat) -> list[tuple[str, str]]:
    return [(family.default, family.default_effort) for family in (cat.claude, cat.openai) if family.default_effort]


def _default(family) -> Callable:
    return lambda cat: [family(cat).default]


def _menu_want(family) -> Callable:
    return lambda cat: _default_first(family(cat)) + [family(cat).default]


def _lists_want(cat) -> list[str]:
    return _modes(cat) + _default_first(cat.claude) + _default_first(cat.openai)


def _set_want(cat) -> list[str]:
    return ["", *_modes(cat), *cat.aliases]


def _guide_want(cat) -> list[str]:
    return ["Claude", *_default_first(cat.claude), "OpenAI", *_default_first(cat.openai),
            cat.claude.default, cat.openai.default]


MARKED: dict[tuple[str, str], tuple[Callable, Callable]] = {
    (SH, "lists"): (_sh_lists, _lists_want),
    (SH, "aliases"): (lambda only: re.findall(r"([a-z-]+)\) extractor_alias=([a-z-]+) ;;",
                                              only(r"((?:    [a-z-]+\) extractor_alias=[a-z-]+ ;;\n)+)")),
                      lambda cat: list(cat.aliases.items())),
    (SH, "mode menu"): (_menu("Which dream extractor"), lambda cat: list(cat.menu_order)),
    (SH, "claude menu"): (_menu("Which Claude model"), _menu_want(claude)),
    (SH, "openai menu"): (_menu("Which GPT model"), _menu_want(openai)),
    (SH, "retired models"): (lambda only: re.findall(
        rf'openai-\*:({MODEL})\|sidecar:\1\) retired_model ({MODEL}) "([^"]+)" ;;',
        only(r'case "\$EXTRACTOR:\$MODEL" in\n((?: +(?:#|openai-).*\n)+) +esac')), _retired_want),
    (PS, "retired models"): (lambda only: re.findall(
        rf'"({MODEL})" = @\("({MODEL})", "([^"]+)"\)', only(r"\$retiredModels = @\{([^}]*)\}")), _retired_want),
    (PS, "validate set"): (_validate_set, _set_want),
    (PS, "lists"): (_ps_lists, _lists_want),
    (PS, "aliases"): (lambda only: re.findall(r'"([a-z-]+)" = "([a-z-]+)"', only(r"\$extractorAliases = @\{([^}]*)\}")),
                      lambda cat: list(cat.aliases.items())),
    (PS, "mode menu"): (_menu("Which dream extractor"), lambda cat: list(cat.menu_order)),
    (PS, "claude menu"): (_menu("Which Claude model"), _menu_want(claude)),
    (PS, "openai menu"): (_menu("Which GPT model"), _menu_want(openai)),
    ("ops/install.ps1", "validate set"): (_validate_set, _set_want),
    **{(f"{AUTOSTART[key]}.{shell}", name): spot
       for key, label, family in (("claude", "Claude", claude), ("openai", "OpenAI", openai))
       for shell, name, spot in (
           ("sh", "help", (_autostart_help(label), _menu_want(family))),
           ("sh", "default", (_line(r'(?m)^MODEL="([^"]+)"$'), _default(family))),
           ("sh", "empty model", (_line(r'(?m)^\[ -n "\$MODEL" \] \|\| MODEL="([^"]+)"$'), _default(family))),
           ("ps1", "help", (_autostart_help(label), _menu_want(family))),
           ("ps1", "default", (_line(r'(?m)^    \[string\]\$Model = "([^"]+)",$'), _default(family))))},
    (GUIDE, "mode table"): (lambda only: re.findall(r"(?m)^\| `([a-z-]+)` \|", only(GUIDE_BLOCK)), _modes),
    (GUIDE, "models"): (_guide_models, _guide_want),
    (CONSOLE, "dreamer models"): (
        lambda only: re.findall(r'id: "([^"]+)"', only(r"(?s)DREAMER_MODELS = \[(.*?)\n\]")),
        lambda cat: [m["id"] for family in (cat.claude, cat.openai) for m in family.models]),
    (NATIVE, "claude shim models"): (lambda only: _ids(only(r"Self::Claude => &\[([^\]]*)\]")),
                                     lambda cat: _shims_order(cat.claude)),
    (NATIVE, "openai shim models"): (lambda only: _ids(only(r"Self::Codex => &\[([^\]]*)\]")),
                                     lambda cat: _shims_order(cat.openai)),
    (NATIVE, "default effort"): (lambda only: re.findall(
        rf'\("({MODEL})", "([a-z]+)"\)', only(r"const EFFORTS: [^=]*= &\[([^\]]*)\];")), _efforts_want),
    (NATIVE, "retired models"): (lambda only: re.findall(
        rf'\("({MODEL})", "({MODEL})", "([^"]+)"\)', only(r"const RETIRED: [^=]*= &\[([^\]]*)\];")), _retired_want),
    (DAEMON, "retired models"): (lambda only: re.findall(
        rf'\("({MODEL})", "({MODEL})", "([^"]+)"\)', only(r"const RETIRED: [^=]*= &\[([^\]]*)\];")), _retired_want),
    (NATIVE, "managed claude default"): (_line(r'Kind::Claude if managed => "([^"]+)"'), _default(claude)),
    (NATIVE, "codex default"): (_line(r'Kind::Codex => "([^"]+)"'), _default(openai)),
    ("rust/shim/src/cli/installer/state.rs", "installer modes"): (
        lambda only: re.findall(r'"([a-z-]+)"', only(r"const MODES: \[&str; \d+\] = \[([^\]]*)\];")), _modes),
}


# ── the copies kept by hand ──────────────────────────────────────────────────


@dataclasses.dataclass(frozen=True)
class Spot:
    """read: the ids, or the default, in exactly this copy's text. want: the
    catalogue's. beside: the file with legitimate text added that is not this
    copy's business. add: the file after the edit a person makes for a new id
    (None where only a default is named)."""
    read: Callable[[str], list[str]]
    want: Callable
    beside: Callable[[str], str]
    add: Callable[[str, str], str] | None = None


def _text_spot(pattern: str, parse: Callable, want: Callable, beside: str, add: str | None = None) -> Spot:
    """A copy inside running text: group 1 of the one match of `pattern`.
    `beside` joins the file as paragraphs of its own, first and last, and
    `add` follows the copy."""
    def edit(text: str, new: str) -> str:
        match = _match(pattern, text)
        _, version, name = [*_parts(new), ""][:3]
        written = add.format(id=new, version=version, name=f" {name.capitalize()}" if name else "")
        return text[:match.end(1)] + written + text[match.end(1):]

    return Spot(lambda text: parse(_only(pattern, text)), want,
                lambda text: f"{beside}\n\n{text}\n{beside}\n", add and edit)


def _usage_spot(pattern: str) -> Spot:
    """The installers' mode list: `beside` follows it in the same comment."""
    def beside(text: str) -> str:
        end = text.index("\n", _match(pattern, text).end()) + 1
        return (text[:end] + "#   endpoint and endpoint-fallback need a URL.\n#   docker    builds the images\n"
                + text[end:])
    spot = _text_spot(pattern, _usage_modes, _modes, "", "#   {id}  a made-up mode\n")
    return dataclasses.replace(spot, beside=beside)


def _python_spot(read: Callable, want: Callable, beside: str, add: Callable | None = None) -> Spot:
    """A copy in a Python file, whose docstring must stay first."""
    return Spot(read, want, lambda text: f"{text}\n{beside}\n", add)


def _json_spot(read: Callable, want: Callable, beside: Callable, add: Callable | None = None) -> Spot:
    def edited(change: Callable, text: str, *new: str) -> str:
        table = json.loads(text)
        change(table, *new)
        return json.dumps(table, indent=1, ensure_ascii=False) + "\n"
    return Spot(lambda text: read(json.loads(text)), want, functools.partial(edited, beside),
                add and functools.partial(edited, add))


PANEL = "memory.dream.extractor_model_override"


def _suggest(table: dict, new: str) -> None:
    next(k["item"] for k in table["knobs"] if k["item"]["path"] == PANEL)["suggestions"].append(new)


def _other_suggestions(table: dict) -> None:
    _suggest(table, "my-local-model")
    beside = next(k["item"] for k in table["knobs"]
                  if k["item"]["path"].startswith("memory.dream.") and k["item"]["path"] != PANEL)
    beside["suggestions"] = ["gpt-0-example"]


def _other_atlas_node(atlas: dict) -> None:
    next(n for n in atlas["nodes"] if n.get("p") != "evals/codex_shim.py")["d"].append("Serves gpt-0-example by default")


def _serve(text: str, new: str) -> str:
    """A new id in a Python shim's /models list."""
    match = _match(r'"extractor",\s*"bench"\]\)', text)
    return f'{text[:match.start()]}"{new}", {text[match.start():]}'


_ids_of = lambda family: lambda cat: [m["id"] for m in family(cat).models]  # noqa: E731
_same = lambda found: [found]  # noqa: E731
_MODES_LIST = (r'"Extractor modes and dreamer models"\):\n((?:(?!# The earlier spellings|# <<< usage)#.*\n)+)'
               r"# The earlier spellings")
_OTHER_LIST = 'OTHER = dict.fromkeys(["claude-example-0", "gpt-0-example"])  # "claude-example-0" is not served here'

READERS: dict[tuple[str, str], Spot] = {
    (KNOBS, "suggestions of memory.dream.extractor_model_override (the Extractor panel)"): _json_spot(
        _suggestions, lambda cat: _ids_of(claude)(cat) + _ids_of(openai)(cat), _other_suggestions, _suggest),
    (GUIDE, "Claude Console list"): _text_spot(
        r"one\s+click\s+between\s+" + RUN + r"\s+\(or\s+any\b", _words, _ids_of(claude),
        "Another card switches between `claude-example-0` and a typed name (or any alias).", " / `{id}`"),
    (GUIDE, "GPT Console list"): _text_spot(
        r"card\s+switches\s+between\s+" + RUN + r"\s+live\b", _words, _ids_of(openai),
        "Another card switches between `gpt-0-example` and `gpt-5.6-sol` on a rerun.", " / `{id}`"),
    (GUIDE, "Codex --model hint"): _text_spot(
        r"extractor-shim codex --repo \. +# --model ([^\n]+?) to change the default", _words,
        lambda cat: [m["id"] for m in cat.openai.models if m["id"] != cat.openai.default],
        "    pseudolife-mcp extractor-shim claude --repo .   # --model claude-example-0 to change the default", " / {id}"),
    (GUIDE, "GPT menu summary"): _text_spot(
        r"prompts\s+for\s+the\s+GPT\s+dreamer\s+\(([^()]+)\)", _gpt_summary, _ids_of(openai),
        "It never prompts for the GPT dreamer when --model names one (GPT-0 Example, say).", ", GPT-{version}{name}"),
    (GUIDE, "Claude default"): _text_spot(
        r"Claude-primary\s+fallback\s+setup\s+\(default\s+dreamer\s+model\s+`([^`]+)`\)", _same, _default(claude),
        "Another setup (default dreamer model `claude-example-0`) is made up."),
    (GUIDE, "Codex default"): _text_spot(
        r"`127\.0\.0\.1:8086`,\s+serving\s+`([^`]+)`\s+by\s+default", _same, _default(openai),
        "Another endpoint, serving `gpt-0-example` by default, is no business of this one."),
    ("README.md", "GPT versions"): _text_spot(
        r"on\s+a\s+signed-in\s+ChatGPT\s+plan:\s+([^()]+?)\s+\(", lambda listed: [word.removeprefix("GPT-") for word in _words(listed)],
        lambda cat: list(dict.fromkeys(_parts(m["id"])[1] for m in cat.openai.models)),
        "A free ChatGPT plan: GPT-0 (`gpt-0-example`) only.", ", GPT-{version}"),
    ("README.md", "Codex default"): _text_spot(
        r"on\s+a\s+signed-in\s+ChatGPT\s+plan:\s+[^()]+\(`([^`]+)`\s+by\s+default\)", _same, _default(openai),
        "Another shim (`gpt-0-example` by default) is made up."),
    ("docs/atlas/atlas.json", "Codex default"): _json_spot(_atlas_default, _default(openai), _other_atlas_node),
    ("evals/claude_shim.py", "/models list"): _python_spot(
        _shim_models, lambda cat: [*_shims_order(cat.claude), "extractor", "bench"], _OTHER_LIST, _serve),
    ("evals/claude_shim.py", "default effort"): _python_spot(
        _table("DEFAULT_EFFORT", lambda table: list(table.items())), _efforts_want,
        'OTHER_EFFORT = {"claude-example-0": "low"}'),
    ("evals/codex_shim.py", "retired models"): _python_spot(
        _table("RETIRED", lambda table: [(gone, *row) for gone, row in table.items()]), _retired_want,
        'OTHER_RETIRED = {"gpt-0-example": ("gpt-1-example", "1 January 2026")}'),
    ("evals/codex_shim.py", "/models list"): _python_spot(
        _shim_models, lambda cat: [*_shims_order(cat.openai), "extractor", "bench"], _OTHER_LIST, _serve),
    ("evals/codex_shim.py", "--model default"): _python_spot(
        _flag_default, _default(openai), 'other.add_argument("--judge-model", default="gpt-0-example")'),
    ("evals/codex_shim.py", "usage line"): _python_spot(
        _one(r"python evals/codex_shim\.py(?:\s+\[(?!--model)[^\]]*\])*\s+\[--model ([^\]\s]+)\]"), _default(openai),
        "# python evals/other.py [--model gpt-0-example]"),
    ("evals/codex_shim.py", "GPT version served"): _python_spot(
        _one(r'\A"""OpenAI-compatible shim serving GPT-([\w.]*\w) via'), lambda cat: [_parts(cat.openai.default)[1]],
        "# An OpenAI-compatible shim serving GPT-0 via another CLI would be a new file."),
    ("ops/shim_autostart.py", "Claude default"): _python_spot(
        _kind_default("claude"), _default(claude), 'OTHER = {"claude": {"defaults": {"model": "claude-example-0"}}}'),
    ("ops/shim_autostart.py", "Codex default"): _python_spot(
        _kind_default("codex"), _default(openai), 'OTHER = {"codex": {"defaults": {"model": "gpt-0-example"}}}'),
    ("ops/.env.example", "Claude default"): _text_spot(
        r"(?m)^#PSEUDOLIFE_CLAUDE_SHIM_MODEL=(\S+)", _same, _default(claude),
        "# PSEUDOLIFE_CLAUDE_SHIM_MODEL=claude-example-0 would serve another model.\n#PSEUDOLIFE_CLAUDE_SHIM_MODELS=x"),
    ("ops/.env.example", "Codex default"): _text_spot(
        r"(?m)^#PSEUDOLIFE_CODEX_SHIM_MODEL=(\S+)", _same, _default(openai),
        "# PSEUDOLIFE_CODEX_SHIM_MODEL=gpt-0-example would serve another model.\n#PSEUDOLIFE_CODEX_SHIM_MODELS=x"),
    # --help prints what stands between the usage markers, so the list must.
    (SH, "usage text"): _usage_spot(r"# >>> usage >>>\n(?:(?!# <<< usage).*\n)*?.*" + _MODES_LIST),
    (PS, "header text"): _usage_spot(_MODES_LIST),
}


def _problem(path: str, name: str, text: str, cat) -> str | None:
    """What is wrong with one copy, in words a person can act on, or None."""
    by_hand = (path, name) in READERS
    want = (READERS[path, name].want if by_hand else MARKED[path, name][1])(cat)
    try:
        found = READERS[path, name].read(text) if by_hand else MARKED[path, name][0](_in_block(name, text))
    except NotFound as error:
        return (f"{path}: the reader of the {name} did not find it ({error}). If the text was reworded on purpose, "
                "update that reader in tests/test_extractor_model_lists.py.")
    # The contract recorder needs the Python shims' lists in the native order.
    if by_hand and name != "/models list" and sorted(found) == sorted(want) or found == want:
        return None
    fix = (f"This copy is kept by hand, so edit it there: `{COMMAND}` does not write it." if by_hand
           else f"Run `{COMMAND}`. If it has nothing to write, the words to edit are the catalogue's own: in the "
                'guide, the default\'s entry, and no other, begins "the default".')
    return f"{path}: the {name} names {found}, but {gen.CATALOGUE} says {want}. {fix}"


def _problems(path: str, text: str, cat) -> dict[str, str]:
    found = {name: _problem(path, name, text, cat) for where, name in [*MARKED, *READERS] if where == path}
    return {name: problem for name, problem in found.items() if problem}


# ── every copy is current, and every copy has a reader ───────────────────────


@pytest.mark.parametrize("path", sorted(gen.FILES))
def test_every_marked_copy_matches_the_catalogue(path):
    try:
        _, changed = gen.render(path, _read(path).split("\n"), CAT)
    except gen.CatalogueError as error:
        pytest.fail(str(error))
    assert not changed, (f"{path}: {', '.join(changed)} differ from {gen.CATALOGUE}. "
                         f"Edit the catalogue, not the copy, then run `{COMMAND}`.")


@pytest.mark.parametrize("path,name", sorted([*MARKED, *READERS]))
def test_every_copy_names_what_the_catalogue_names(path, name):
    problem = _problem(path, name, _read(path), CAT)
    assert problem is None, problem


def test_every_copy_has_a_reader():
    """The marked blocks the script writes, and the list of hand edits it
    prints, are exactly the copies read here."""
    assert set(MARKED) == {(path, block.name) for path, blocks in gen.FILES.items() for block in blocks}
    assert set(READERS) == {(hand.path, hand.name) for hand in gen.HAND} and len(gen.HAND) == len(READERS)
    assert all(hand.why and hand.changes for hand in gen.HAND)
    steps = "\n".join(gen.STEPS)
    for hand in gen.HAND:
        if hand.changes != ("mode",):
            assert f"{hand.path}, {hand.name}: for " in steps or f"{hand.path} ({hand.name})" in steps, hand
    assert "test_config_knobs_golden.py" in gen.STEPS[-1]


def test_help_prints_no_marker():
    usage = _only(r"(?s)# >>> usage >>>\n(.*?)# <<< usage <<<", _read(SH))
    assert "extractor catalogue:" not in usage


# ── text a reader or the script must leave alone ─────────────────────────────


@pytest.mark.parametrize("path,name", sorted(MARKED))
def test_the_same_code_elsewhere_in_the_file_passes(path, name):
    """Another list, default or menu of the same shape, naming other models,
    before or after the marked one: neither the script nor a reader takes it
    for the copy."""
    lines = _read(path).split("\n")
    start, stop = gen.spans(path, lines)[name]
    alike = [re.sub(r"\b(claude|gpt|openai|sidecar|endpoint)\b", r"\1-example", line)
             for line in [*lines[start - 2:start - 1], *lines[start:stop], *lines[stop + 1:stop + 2]]]
    for beside in ([*alike, "", *lines], [*lines, "", *alike, ""]):
        assert _problems(path, "\n".join(beside), CAT) == {}
        assert gen.render(path, beside, CAT) == (beside, [])


@pytest.mark.parametrize("path,name", sorted(READERS))
def test_legitimate_text_beside_a_hand_kept_copy_passes(path, name):
    text = _read(path)
    beside = READERS[path, name].beside(text)
    assert beside != text
    assert _problems(path, beside, CAT) == {}
    if path in gen.FILES:
        assert gen.render(path, beside.split("\n"), CAT)[1] == []


def test_legitimate_text_in_the_guide_section_passes():
    """Round three's near misses: a table keyed by a backticked word, a lone
    family bullet, a nested item that names a model, and prose that names the
    markers, in the section that holds the lists."""
    lines = _read(GUIDE).split("\n")
    added = ("| Flag | Meaning |\n|---|---|\n| `--model` | the dreamer model |\n| `endpoint` | see above |\n\n"
             "- OpenAI:\n  - `gpt-6-sol`: named in a nested item, not a list entry.\n\n"
             "The extractor catalogue: one list. `# >>> extractor catalogue: lists >>>` opens a block of it.\n").split("\n")
    for start, stop in gen.spans(GUIDE, lines).values():
        for at in (start - 1, stop + 1):  # just before the start marker, just after the end one
            beside = [*lines[:at], "", *added, *lines[at:]]
            assert _problems(GUIDE, "\n".join(beside), CAT) == {}
            assert gen.render(GUIDE, beside, CAT) == (beside, [])


@pytest.mark.parametrize("char", ['"', "$", "`", "\\", "\u201c", "\u201d", "\u201e"])
def test_text_an_installer_quotes_refuses_what_either_shell_would_read(tmp_path, char):
    """A menu note is printed inside double quotes by sh and by PowerShell,
    which also ends a string at a typographic double quote: the catalogue
    refuses such text before anything is written."""
    target = tmp_path / gen.CATALOGUE
    target.parent.mkdir(parents=True)
    text = (ROOT / gen.CATALOGUE).read_text(encoding="utf-8")  # any line endings, as gen.load accepts
    notes = list(re.finditer(r'(?m)^menu = ".*"$', text))
    for note in (notes[0], notes[-1]):  # a mode's, and a model's
        target.write_text(f"{text[:note.start()]}menu = 'fast {char}low latency{char}'{text[note.end():]}", encoding="utf-8")
        with pytest.raises(gen.CatalogueError, match="menu holds"):
            gen.load(tmp_path)


# ── a copy that drifts fails ─────────────────────────────────────────────────


@pytest.mark.parametrize("path,name", sorted(MARKED))
def test_a_hand_edit_inside_a_marked_copy_fails(path, name):
    """One changed character, or two lines swapped: the byte comparison names
    the block, and the next write puts it back."""
    lines = _read(path).split("\n")
    start, stop = gen.spans(path, lines)[name]
    edits = [lines[:start] + [lines[start] + "x"] + lines[start + 1:]]
    swap = next((i for i in range(start, stop - 1) if lines[i] != lines[i + 1]), None)
    if swap is not None:
        edits.append(lines[:swap] + [lines[swap + 1], lines[swap]] + lines[swap + 2:])
    for edited in edits:
        new, changed = gen.render(path, edited, CAT)
        assert changed == [name] and new == lines


@pytest.mark.parametrize("path,name", sorted(READERS))
def test_a_hand_kept_copy_that_drifts_fails(path, name):
    """The catalogue moves on and the copy does not: the failure names the
    file and says to edit it by hand. So does the text going away."""
    text = _read(path)
    [hand] = [hand for hand in gen.HAND if (hand.path, hand.name) == (path, name)]
    for change in hand.changes:
        problem = _problem(path, name, text, _changed(change))
        assert problem and problem.startswith(f"{path}: the {name} names") and "by hand" in problem, (change, problem)
    gone = '{"knobs": [], "nodes": []}' if path.endswith(".json") else ""
    assert "did not find it" in _problem(path, name, gone, CAT)


def test_a_mode_missing_or_repeated_in_the_usage_text_fails():
    """Round three's finding 3: a row moved below the alias note, past an
    empty line, is no longer in the list. The script leaves the text alone."""
    text = _read(SH)
    row = _only(rf"(?m)^(#   {CAT.mode_ids[-1]}  .*\n)", text)
    note = _only(r"(?m)^(# The earlier spellings.*\n)", text)
    moved = text.replace(row, "").replace(note, f"{note}\n{row}")
    repeated = text.replace(row, row * 2)
    for edited in (moved, repeated):
        assert set(_problems(SH, edited, CAT)) == {"usage text"}
        assert gen.render(SH, edited.split("\n"), CAT) == (edited.split("\n"), [])


# ── the script writes only between its markers ───────────────────────────────


def _marker_faults(path: str):
    lines = _read(path).split("\n")
    first, second = gen.FILES[path][:2]
    begin, end = first.marker(">>>"), first.marker("<<<")
    at = {marker: next(i for i, line in enumerate(lines) if line.strip() == marker)
          for marker in (begin, end, second.marker(">>>"))}
    without = lambda index: lines[:index] + lines[index + 1:]  # noqa: E731
    replaced = lambda index, line: lines[:index] + [line] + lines[index + 1:]  # noqa: E731
    yield "no start marker", without(at[begin]), end
    yield "no end marker", without(at[end]), begin
    last = next(line for line in reversed(lines) if line.strip() in {block.marker("<<<") for block in gen.FILES[path]})
    yield "no end marker on the last block", [line for line in lines if line != last], "has no end marker after it"
    yield "neither marker", [line for line in lines if line.strip() not in (begin, end)], begin
    yield "a second start marker", lines[:at[begin]] + [begin] + lines[at[begin]:], begin
    yield "a second end marker", lines[:at[end]] + [end] + lines[at[end]:], end
    yield "a second pair", lines + [begin, end], begin
    yield "end before start", [begin if line.strip() == end else end if line.strip() == begin else line
                               for line in lines], end
    yield "a block inside a block", replaced(at[end], "") + [end], begin
    yield "a misspelt name", replaced(at[begin], begin.replace(first.name, first.name + "z")), first.name + "z"
    yield "a cut marker", replaced(at[begin], begin.replace(f"{first.name} >>>", f"{first.name} >>")), f"{first.name} >>"


@pytest.mark.parametrize("path,fault,lines,marker", [
    pytest.param(path, *fault, id=f"{path}: {fault[0]}") for path in (SH, GUIDE) for fault in _marker_faults(path)])
def test_a_broken_marker_refuses_naming_the_file_and_the_marker(path, fault, lines, marker):
    with pytest.raises(gen.CatalogueError) as error:
        gen.render(path, lines, CAT)
    assert path in str(error.value) and marker in str(error.value), (fault, str(error.value))


@pytest.mark.parametrize("name", [block.name for block in gen.FILES[GUIDE]])
def test_text_put_inside_a_guide_list_leaves_no_second_copy(name):
    """Round three's finding 2 and advisory: an empty line, a paragraph or a
    rewrapped entry inside a list used to end it, and the rest survived a
    write as a stale copy. The markers end it now, wherever it is split."""
    lines = _read(GUIDE).split("\n")
    start, stop = gen.spans(GUIDE, lines)[name]
    for index in range(start, stop + 1):
        for added in ([""], ["", "Some prose.", ""], ["", "  - `gpt-6.1-sol`:", "    GPT-6.1 flagship."]):
            assert gen.render(GUIDE, lines[:index] + added + lines[index:], CAT) == (lines, [name])


# ── adding a model, and promoting a default ──────────────────────────────────


def _with_model(cat, key: str, model_id: str):
    family = cat.family(key)
    model = {"id": model_id, "label": "Example", "console": "a made-up model", "menu": "a made-up model",
             "guide": "a made-up model."}
    return dataclasses.replace(cat, **{key: dataclasses.replace(family, models=family.models + (model,))})


def _promoted(cat, key: str, model_id: str):
    """The default moves, with the guide's words for both models."""
    family = cat.family(key)
    words = {family.default: "an earlier default.", model_id: "the default."}
    models = tuple({**m, "guide": words.get(m["id"], m["guide"])} for m in family.models)
    return dataclasses.replace(cat, **{key: dataclasses.replace(family, default=model_id, models=models)})


def _changed(change: str):
    """The catalogue after one of gen.HAND's changes."""
    if change == "mode":
        mode = {"id": "example-mode", "menu": "made up", "guide_primary": "made up", "guide_sidecar": "made up"}
        return dataclasses.replace(CAT, modes=CAT.modes + (mode,), menu_order=(*CAT.menu_order, "example-mode"))
    if change == "retired model":
        gone = {"id": "gpt-0-example", "successor": CAT.openai.default, "retired_on": "2026-01-01"}
        return dataclasses.replace(CAT, openai=dataclasses.replace(CAT.openai, retired=(*CAT.openai.retired, gone)))
    if change.endswith(" default"):
        key = change.removesuffix(" default")
        family = CAT.family(key)
        version = lambda model: _parts(model)[1]  # noqa: E731
        other = [m for m in family.ids if m != family.default]
        return _promoted(CAT, key, next((m for m in other if version(m) != version(family.default)), other[0]))
    return _with_model(CAT, *{"claude model": ("claude", "claude-example-0"), "openai model": ("openai", "gpt-0-example"),
                              "gpt version": ("openai", "gpt-0-example")}[change])


def _outside(path: str, lines: list[str]) -> list[str]:
    """The lines the script may not write: everything but its blocks."""
    keep = [True] * len(lines)
    for start, stop in gen.spans(path, lines).values():
        keep[start:stop] = [False] * (stop - start)
    return [line for line, kept in zip(lines, keep) if kept]


def _write(texts: dict[str, str], cat) -> dict[str, list[str]]:
    """What the script does to every marked copy; the blocks it changed."""
    reached = {}
    for path in gen.FILES:
        before = texts[path].split("\n")
        after, changed = gen.render(path, before, cat)
        assert _outside(path, after) == _outside(path, before), f"{path}: a write changed text outside its markers"
        assert gen.render(path, after, cat) == (after, []), f"{path}: a second write changed it again"
        texts[path] = "\n".join(after)
        if changed:
            reached[path] = changed
    return reached


def _all_problems(texts: dict[str, str], cat) -> dict[tuple[str, str], str]:
    return {(path, name): problem for path in texts for name, problem in _problems(path, texts[path], cat).items()}


def _texts() -> dict[str, str]:
    return {path: _read(path) for path in sorted({path for path, _ in [*MARKED, *READERS]})}


ADDITIONS = {
    "a Claude model": [("claude", "claude-example-0")],
    "a new GPT version": [("openai", "gpt-0-example")],
    "an earlier GPT version's model": [("openai", f"gpt-{_parts(CAT.openai.ids[0])[1]}-example")],
    "a long id": [("openai", "gpt-0.10-averyveryverylongmadeupname")],
    "four GPT versions in turn": [("openai", f"gpt-0.{n}-example") for n in range(1, 5)],
}


@pytest.mark.parametrize("added", ADDITIONS.values(), ids=list(ADDITIONS))
def test_adding_a_model_is_one_catalogue_edit_the_listed_hand_edits_and_one_write(added):
    """The whole journey `--steps` describes. Before the hand edits the guard
    names exactly the copies that step lists; after them it is green."""
    cat, texts = CAT, _texts()
    for key, model_id in added:
        offered = {_parts(m)[1] for m in cat.openai.ids}
        cat = _with_model(cat, key, model_id)
        due = {f"{key} model"} | ({"gpt version"} if key == "openai" and _parts(model_id)[1] not in offered else set())
        reached = _write(texts, cat)
        shell = AUTOSTART[key]
        assert reached == {
            SH: sorted([f"{key} menu", "lists"]), PS: sorted([f"{key} menu", "lists"]), f"{shell}.sh": ["help"],
            f"{shell}.ps1": ["help"], GUIDE: ["models"], CONSOLE: ["dreamer models"], NATIVE: [f"{key} shim models"]}
        stale = {(hand.path, hand.name) for hand in gen.HAND if due & set(hand.changes)}
        assert set(_all_problems(texts, cat)) == stale
        for path, name in sorted(stale):
            texts[path] = READERS[path, name].add(texts[path], model_id)
        assert _all_problems(texts, cat) == {}
        assert _write(texts, cat) == {}


@pytest.mark.parametrize("key,stem", [("claude", "claude-"), ("openai", "gpt-0-")])
def test_an_id_of_any_length_reads_back_wherever_the_lines_break(key, stem):
    """The help comments and the PowerShell lists wrap, so an id's length
    moves every break after it. Offered or promoted, each reads back."""
    paths = [f"{AUTOSTART[key]}.sh", f"{AUTOSTART[key]}.ps1", PS]
    for length in range(2, 60):
        offered = _with_model(CAT, key, stem + "x" * length)
        for cat in (offered, _promoted(offered, key, stem + "x" * length)):
            for path in paths:
                lines = gen.render(path, _read(path).split("\n"), cat)[0]
                assert _problems(path, "\n".join(lines), cat) == {}
                assert gen.render(path, lines, cat) == (lines, [])


@pytest.mark.parametrize("key,promoted", [(key, model) for key in ("claude", "openai")
                                          for model in _default_first(CAT.family(key))[1:]])
def test_promoting_any_model_reaches_every_copy_that_names_the_default(key, promoted):
    """Whichever model is today's default. The marked copies follow in one
    write, the hand-kept ones are exactly the listed ones, and swapping the
    two ids there is enough."""
    was = CAT.family(key).default
    cat, texts = _promoted(CAT, key, promoted), _texts()
    reached = _write(texts, cat)
    default = "managed claude default" if key == "claude" else "codex default"
    shell = AUTOSTART[key]
    assert reached == {
        SH: sorted([f"{key} menu", "lists"]), PS: sorted([f"{key} menu", "lists"]),
        f"{shell}.sh": ["default", "empty model", "help"],
        f"{shell}.ps1": ["default", "help"], GUIDE: ["models"],
        NATIVE: ["default effort", default] if key == "claude" else [default]}
    listed = {(hand.path, hand.name) for hand in gen.HAND if f"{key} default" in hand.changes}
    same_version = _parts(promoted)[1] == _parts(was)[1]
    assert set(_all_problems(texts, cat)) == listed - (
        {("evals/codex_shim.py", "GPT version served")} if same_version else set())
    for path in {path for path, _ in listed}:
        swapped = re.sub(rf"(?<![\w.-])(?:{re.escape(was)}|{re.escape(promoted)})(?![\w-]|\.\w)",
                         lambda match: promoted if match[0] == was else was, texts[path])
        if served := re.search(r"dict\.fromkeys\(\[[^\]]*\]\)", texts[path]):  # a promotion leaves /models as it is
            swapped = re.sub(r"dict\.fromkeys\(\[[^\]]*\]\)", lambda _: served[0], swapped)
        if table := re.search(r"(?m)^RETIRED = \{[^}]*\}", texts[path]):  # and the retired ids' successors
            swapped = re.sub(r"(?m)^RETIRED = \{[^}]*\}", lambda _: table[0], swapped)
        if path not in gen.FILES:
            texts[path] = swapped.replace(f"serving GPT-{_parts(was)[1]} via", f"serving GPT-{_parts(promoted)[1]} via")
        else:  # the guide: only the text outside the marked lists is a person's
            texts[path] = "\n".join(gen.render(path, swapped.split("\n"), cat)[0])
    assert _all_problems(texts, cat) == {}


def test_check_names_the_stale_file_and_the_command_and_keeps_line_endings(tmp_path):
    """--check on a tree whose catalogue gained a model, with every file
    checked out CRLF as on Windows: each stale copy and the command are named,
    and the rewrite keeps CRLF."""
    for rel in [gen.CATALOGUE, *gen.FILES]:
        target = tmp_path / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes((ROOT / rel).read_bytes().replace(b"\r\n", b"\n").replace(b"\n", b"\r\n"))
    assert gen.report(gen.plan(tmp_path)) == []
    catalogue = tmp_path / gen.CATALOGUE
    catalogue.write_bytes(catalogue.read_bytes().replace(
        b"[family.openai]", b'[[family.claude.model]]\r\nid = "claude-example-0"\r\nlabel = "Example 9"\r\n'
        b'console = "a made-up model"\r\nmenu = "a made-up model"\r\nguide = "a made-up model."\r\n\r\n'
        b"[family.openai]"))
    results = gen.plan(tmp_path)
    lines = gen.report(results)
    assert lines[-1] == f"Run `{COMMAND}`."
    assert f"{SH}: claude menu, lists differ from {gen.CATALOGUE}" in lines
    assert len(lines) == 8
    for result in results:
        assert result.data.count(b"\n") == result.data.count(b"\r\n"), result.path


# ── decisions and behaviour ──────────────────────────────────────────────────


# Maintainer decisions of 23 December 2026, exceptions to the rule that a
# default moves only with a measured ladder run: claude-opus-5-6 at high
# effort, and gpt-6.1-terra because OpenAI retires gpt-5.6-terra from Codex.
# Both ladder runs are pending. Before them, claude-opus-5-5 was promoted
# 2026-09-29 on the paired ladder gate
# (evals/results/ladder-opus55-paired-verdict-threshold.json).
@pytest.mark.parametrize("key,default", [("claude", "claude-opus-5-6"), ("openai", "gpt-6.1-terra")])
def test_every_place_names_the_same_default(key, default):
    """The catalogue's default is the recorded decision; the tests above hold
    every copy that names it to the catalogue."""
    assert CAT.family(key).default == default and default in CAT.family(key).decision


@pytest.mark.parametrize("old,mode", [("sonnet-only", "claude-only"), ("sonnet-fallback", "claude-fallback"),
                                      ("codex-only", "openai-only"), ("codex-fallback", "openai-fallback")])
def test_the_old_mode_names_survive_only_as_aliases(old, mode):
    """The model-era names stay accepted (both installers, and both
    -Extractor ValidateSets) but are listed nowhere as modes."""
    assert CAT.aliases[old] == mode
    assert f"    {old}) extractor_alias={mode} ;;" in _read(SH)
    assert f'"{old}" = "{mode}"' in _read(PS)
    named = lambda path, name: MARKED[path, name][0](_in_block(name, _read(path)))  # noqa: E731
    assert old in named(PS, "validate set") and old in named("ops/install.ps1", "validate set")
    for path, name in ((SH, "lists"), (PS, "lists"), (GUIDE, "mode table"),
                       ("rust/shim/src/cli/installer/state.rs", "installer modes")):
        assert old not in named(path, name)
    assert old not in CAT.mode_ids


def test_no_text_says_an_unmeasured_default_was_measured():
    """The two defaults moved without a ladder run, so neither their notes
    nor the GPT modes' may claim one, and no menu recommends a model."""
    for family in (CAT.claude, CAT.openai):
        notes = " ".join(family.model(family.default)[field] for field in ("console", "menu", "guide"))
        assert "ot yet measured on the extraction ladder" in notes or "unmeasured" in notes
        assert not re.search(r"recommend|clears|(?<!un)(?<!yet )measured", notes), notes
        assert "pending" in family.decision
        for model in family.models:
            assert "recommend" not in model["console"] + model["menu"] + model["guide"], model["id"]
    for mode in CAT.modes:
        assert "ladder-measured" not in mode["menu"], mode["id"]


def test_no_console_knob_suggests_a_retired_model():
    """The Extractor panel's override is not the only knob with model names:
    the judges and the config-owned extractor model have their own lists."""
    retired = {gone["id"] for family in (CAT.claude, CAT.openai) for gone in family.retired}
    offered = {k["item"]["path"]: retired & set(k["item"].get("suggestions") or [])
               for k in json.loads(_read(KNOBS))["knobs"]}
    assert retired and not {path: ids for path, ids in offered.items() if ids}


def test_a_retired_model_is_offered_nowhere_and_has_a_live_successor():
    for family in (CAT.claude, CAT.openai):
        for gone in family.retired:
            assert gone["id"] not in family.ids and gone["successor"] in family.ids
    assert {gone["id"]: gone["successor"] for gone in CAT.openai.retired} == {
        "gpt-5.6-terra": "gpt-6.1-terra", "gpt-5.6-sol": "gpt-6.2-sol"}


# offered line, chosen line, Enter line
_SH_MENU = (r'(?m)^\s*echo "  (\d+)\) ([\w.-]+)',
            r'(?m)^\s*(?:""\|)?(\d+)\) (?:MODEL|EXTRACTOR)=([\w.-]+) ;;',
            r'(?m)^\s*""\|(\d+)\) (?:MODEL|EXTRACTOR)=([\w.-]+) ;;')
_PS_MENU = (r'(?m)^\s*Write-Host "  (\d+)\) ([\w.-]+)',
            r'(?m)^\s*"(\d+)" \{ \$(?:Model|Extractor) = "([\w.-]+)" \}',
            r'(?m)^\s*(?:\{ \$_ -in "", "(\d+)" \}|""()) \{ \$(?:Model|Extractor) = "([\w.-]+)" \}')


@pytest.mark.parametrize("rel,patterns", [(SH, _SH_MENU), (PS, _PS_MENU)], ids=["sh", "ps1"])
@pytest.mark.parametrize("question,ends,enter", [
    ("Which dream extractor", ("\nfi\n", "\n}\n"), "sidecar"),
    ("Which Claude model", ('step "Dreamer model', 'Step "Dreamer model'), CAT.claude.default),
    ("Which GPT model", ('step "Dreamer model', 'Step "Dreamer model'), CAT.openai.default),
], ids=["mode", "claude", "openai"])
def test_each_menu_number_picks_the_name_it_shows(rel, patterns, question, ends, enter):
    """A menu line `N) name` and the case arm for N must name the same thing,
    and Enter must pick what the prompt says, so reordering a menu cannot
    leave the number a user types pointing at a different model."""
    offered_pat, chosen_pat, enter_pat = patterns
    block = _only(rf'(?s)"{question}(.*?){re.escape(ends[rel == PS])}', _read(rel))
    offered = dict(re.findall(offered_pat, block))
    chosen = dict(re.findall(chosen_pat, block))
    [pick] = re.findall(enter_pat, block)
    if pick[0]:  # PowerShell's `{ $_ -in "", "1" }` arm is choice 1 too
        chosen.setdefault(pick[0], pick[-1])
    assert offered and offered == chosen, (rel, question, offered, chosen)
    assert pick[-1] == enter, (rel, question, pick)
    number = next(n for n, name in offered.items() if name == enter)
    assert re.search(rf"Choose [\d/-]+ \(Enter = {number}\b", block), (rel, question, number)
