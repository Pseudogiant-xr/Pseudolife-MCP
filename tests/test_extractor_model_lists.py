"""One list of extractor modes and dreamer models, wherever it is written.

ops/extractor_catalogue.toml holds the dreamer models of each CLI shim
family, each family's default with its decision, and the extractor modes
with their aliases. ops/gen_extractor_catalogue.py writes every copy from
it: the installers' lists, menus, usage and -Extractor ValidateSet, the shim
autostart scripts' help and defaults, the dreaming guide's lists, the
Console's dreamer menu, the Extractor panel's suggestions, both shims'
/models lists and the native installer's mode list. A model release added in
one place only would leave an installer refusing a model the guide offers,
or the reverse, so this test fails while any list or named default differs
from the catalogue, and names the file and the command that rewrites it.

Readers written here, independent of the generator, check each copy's
order and default too, so a generator that renders the wrong thing cannot
agree with itself; and the tests about behaviour stay: each menu number
picks the name it shows, the old mode names survive only as aliases, and
each family's default is the recorded decision.
"""
from __future__ import annotations

import dataclasses
import importlib.util
import json
from pathlib import Path
import re
import sys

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
SH, PS = "ops/install-native.sh", "ops/install-native.ps1"
GUIDE = "docs/guide/dreaming.md"


def _read(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def _lines(rel: str) -> list[str]:
    return gen.Text.read(ROOT / rel).lines


# ── every copy is current ────────────────────────────────────────────────────


@pytest.mark.parametrize("path", sorted(gen.FILES))
def test_every_copy_matches_the_catalogue(path):
    try:
        _, changed = gen.render(path, _lines(path), CAT)
    except gen.CatalogueError as error:
        pytest.fail(f"{error}. Restore the region's markers or the text around it, then run `{COMMAND}`.")
    assert not changed, (f"{path}: {', '.join(changed)} differ from ops/extractor_catalogue.toml. "
                         f"Edit the catalogue, not the copy, then run `{COMMAND}`.")


def _swap(text: str, a: str, b: str) -> str:
    """Swap two whole ids (claude-opus-5 is not a part of claude-opus-5-5)."""
    word = r"(?<![\w.-]){}(?![\w.-])"
    text = re.sub(word.format(re.escape(a)), "\0", text)
    text = re.sub(word.format(re.escape(b)), a, text)
    return text.replace("\0", b)


def _hand_edits(path: str, region, lines: list[str]):
    """Edits a person might make inside one region: the same ids in another
    order, and one changed character."""
    if isinstance(region, gen.Suggestions):
        table = json.loads("\n".join(lines))
        knob = next(k for k in table["knobs"] if k["item"]["path"] == gen.KNOB)["item"]
        knob["suggestions"] = knob["suggestions"][::-1]
        yield "reordered", (json.dumps(table, indent=1, ensure_ascii=False) + "\n").split("\n")
        return
    if isinstance(region, gen.ShimList):
        text = "\n".join(lines)
        _, ids = region.ids(path, text)
        yield "reordered", _swap(text, ids[0], ids[1]).split("\n")
        return
    if isinstance(region, gen.Value):
        text = "\n".join(lines)
        match = re.search(region.pattern, text, re.M | re.S)
        family = CAT.claude if match["v"].startswith("claude-") else CAT.openai
        other = next(m for m in family.ids if m != match["v"])
        yield "another model", (text[:match.start("v")] + other + text[match.end("v"):]).split("\n")
        return
    start, stop = region.span(path, lines)[:2]
    block = lines[start:stop]
    if isinstance(region, gen.Run):
        # Only the run is derived: the text around it on its lines is not.
        # Edit the run, then lay its lines out as the region does.
        _, _, match, contents = region.span(path, lines)
        text = " ".join(contents[:stop - start])
        items = re.split(r"( / |, | or )", match["run"])
        edits = [("one changed character", match["run"] + "x")]
        if len(items) > 2:
            edits.append(("reordered", "".join([items[2], items[1], items[0], *items[3:]])))
        for label, run in edits:
            new = text[:match.start("run")] + run + text[match.end("run"):]
            laid = ([region.head + new] if region.width is None
                    else gen.wrap(region.head, new.split(" "), region.prefix, region.width))
            yield label, lines[:start] + laid + lines[stop:]
    else:
        yield "one changed character", lines[:start] + [block[0] + "x"] + lines[start + 1:]
        pairs = [i for i in range(len(block) - 1) if block[i] != block[i + 1]]
        if pairs:
            i = pairs[0]
            yield "two lines swapped", (lines[:start] + block[:i] + [block[i + 1], block[i]] + block[i + 2:]
                                        + lines[stop:])


def _regions():
    for path, regions in gen.FILES.items():
        for region in regions:
            yield pytest.param(path, region, id=f"{path}:{region.name}")


@pytest.mark.parametrize("path,region", list(_regions()))
def test_a_hand_edit_inside_a_copy_fails(path, region):
    """Every region is checked: an edit in it fails, so none is decoration."""
    edits = list(_hand_edits(path, region, _lines(path)))
    assert edits
    for label, mutated in edits:
        try:
            _, changed = gen.render(path, mutated, CAT)
        except gen.CatalogueError:
            continue
        assert region.name in changed, f"{path}: {label} inside {region.name} passed"


def test_a_menu_equal_as_a_set_but_reordered_or_reworded_fails():
    """The comparison the set check missed: the same models in another order,
    or one note's wording, while the derived menu itself passes."""
    region = next(r for r in gen.FILES[SH] if r.name == "claude menu")
    lines = _lines(SH)
    start, _ = region.span(SH, lines)
    assert gen.render(SH, lines, CAT)[1] == []
    swapped = lines[:start] + [lines[start + 1], lines[start]] + lines[start + 2:]
    assert gen.render(SH, swapped, CAT)[1] == ["claude menu"]
    reworded = lines[:start] + [lines[start].replace(" — ", " - ")] + lines[start + 1:]
    assert reworded != lines and gen.render(SH, reworded, CAT)[1] == ["claude menu"]


@pytest.mark.parametrize("fault", ["no end marker", "a second start marker", "a malformed marker",
                                   "an unknown region", "a marker in the usage text", "no anchor"])
def test_a_broken_region_refuses_naming_the_file(fault):
    lines = _lines(SH)
    begin = lines.index("# >>> extractor catalogue: lists >>>")
    end = lines.index("# <<< extractor catalogue: lists <<<")
    usage = lines.index("# >>> usage >>>")
    mutated = {
        "no end marker": lines[:end] + lines[end + 1:],
        "a second start marker": lines[:begin] + [lines[begin]] + lines[begin:],
        "a malformed marker": lines[:begin] + ["# >>> extractor catalogue: lists >>"] + lines[begin + 1:],
        "an unknown region": lines[:begin] + ["# >>> extractor catalogue: listz >>>"] + lines[begin + 1:],
        "a marker in the usage text": (lines[:usage + 1] + ["# >>> extractor catalogue: lists >>>"]
                                       + lines[usage + 1:begin] + lines[begin + 1:]),
        "no anchor": [line.replace('"Extractor modes and dreamer models"', '"Extractor modes"')
                      for line in lines],
    }[fault]
    with pytest.raises(gen.CatalogueError, match=re.escape(SH)):
        gen.render(SH, mutated, CAT)


def test_near_misses_pass():
    """A model named in prose outside a list, and an id in test data, are not
    lists: the guard reads neither."""
    lines = _lines(GUIDE)
    prose = lines + ["", "A made-up `claude-example-9`, unlike claude-opus-5, is named here in prose."]
    assert gen.render(GUIDE, prose, CAT)[1] == []
    for left_alone in ("rust/cli_harness/rows/hook.py", "frontend/src/lib/dreamer.test.ts", "llms-full.txt",
                       "rust/producer-census.json"):
        assert left_alone not in gen.FILES


@pytest.mark.parametrize("char", ['"', "$", "`", "\\", "\u201c", "\u201d", "\u201e"])
def test_text_an_installer_quotes_refuses_what_either_shell_would_read(tmp_path, char):
    """A menu note is printed inside double quotes by sh and by PowerShell,
    which also ends a string at a typographic double quote: the catalogue
    refuses such text before anything is written."""
    target = tmp_path / gen.CATALOGUE
    target.parent.mkdir(parents=True)
    text = (ROOT / gen.CATALOGUE).read_text(encoding="utf-8")
    assert text.count('menu = "balanced"') == 1
    target.write_text(text.replace('menu = "balanced"', f"menu = 'balanced {char}low latency{char}'"),
                      encoding="utf-8")
    with pytest.raises(gen.CatalogueError, match="menu holds"):
        gen.load(tmp_path)


def _moved(lines: list[str], line_prefix: str, after_prefix: str) -> list[str]:
    """The first line starting with line_prefix, moved below the first line
    starting with after_prefix."""
    index = next(i for i, line in enumerate(lines) if line.startswith(line_prefix))
    rest = lines[:index] + lines[index + 1:]
    target = next(i for i, line in enumerate(rest) if line.startswith(after_prefix))
    return rest[:target + 1] + [lines[index]] + rest[target + 1:]


def _blank_before(lines: list[str], line_prefix: str) -> list[str]:
    index = next(i for i, line in enumerate(lines) if line.startswith(line_prefix))
    return lines[:index] + [""] + lines[index:]


def _splits():
    yield "guide list split before OpenAI", GUIDE, lambda ls: _blank_before(ls, "- OpenAI:")
    yield "guide list split inside an entry", GUIDE, lambda ls: _blank_before(ls, "    comparison that chose Opus")
    yield "guide list split after its heading", GUIDE, lambda ls: _blank_before(ls, "  - `claude-opus-5-5`:")
    yield "guide table split", GUIDE, lambda ls: _blank_before(ls, "| `claude-only` |")
    for path, continuation in ((SH, "#                    plan or server needed)"),
                               (PS, "#                    -Model) — sidecar never built")):
        yield f"{path} mode line below the list", path, lambda ls: _moved(ls, "#   openai-only ", "# openai-* modes.")
        yield f"{path} continuation below the list", path, lambda ls, c=continuation: _moved(
            ls, c, "# openai-* modes.")


@pytest.mark.parametrize("label,path,split", [pytest.param(*case, id=case[0]) for case in _splits()])
def test_a_list_split_from_its_region_refuses(label, path, split):
    """A region found by the text around it ends at a blank line or a fixed
    line: its lines left outside it (an entry, a heading, a continuation)
    would survive a regeneration as a second, stale copy, so they refuse
    instead, before anything is written."""
    lines = _lines(path)
    with pytest.raises(gen.CatalogueError, match=re.escape(path)):
        gen.render(path, split(lines), CAT)


def _near_misses():
    """Text that looks like a list's lines but is not part of one."""
    yield GUIDE, "## Extractor modes and dreamer models", [
        "", "| Flag | Meaning |", "|---|---|", "| `--model` | the dreamer model |",
        "", "- OpenAI:", "  - `gpt-6-sol`: named in a nested item, not a list entry.", "", "## A note"]
    yield SH, "# <<< usage <<<", ["#   endpoint and endpoint-fallback need a URL."]
    yield PS, "param(", ["#   endpoint and endpoint-fallback need a URL."]


@pytest.mark.parametrize("path,before,added", list(_near_misses()))
def test_text_shaped_like_a_list_but_apart_from_it_passes(path, before, added):
    """The near misses the split refusal must let through: a table keyed by
    a backticked word, a lone family bullet and a nested item elsewhere in
    the guide, and a comment that starts with a mode's name."""
    lines = _lines(path)
    if path == GUIDE:  # at the end of the extractor section, away from its lists
        index = next(i for i, line in enumerate(lines) if line.startswith("## ")
                     and i > lines.index(before))
    else:
        index = lines.index(before)
    assert gen.render(path, lines[:index] + added + lines[index:], CAT)[1] == []


# Every region that names a family's default; a promotion must reach each.
DEFAULT_SITES = {
    "claude": {SH: {"lists", "claude menu"}, PS: {"lists", "claude menu"},
               "ops/install-shim-autostart.sh": {"help", "default", "empty --model"},
               "ops/install-shim-autostart.ps1": {"help", "default"}, "ops/shim_autostart.py": {"claude default"},
               "ops/.env.example": {"claude default"}, GUIDE: {"models", "claude default"},
               "rust/shim/src/extractor_shim/config.rs": {"managed claude default"}},
    "openai": {SH: {"lists", "openai menu"}, PS: {"lists", "openai menu"},
               "ops/install-codex-shim-autostart.sh": {"help", "default", "empty --model"},
               "ops/install-codex-shim-autostart.ps1": {"help", "default"}, "ops/shim_autostart.py": {"codex default"},
               "ops/.env.example": {"codex default"},
               GUIDE: {"models", "codex --model list", "gpt menu summary", "codex default"},
               "README.md": {"codex default"}, "docs/atlas/atlas.json": {"codex default"},
               "evals/codex_shim.py": {"default", "usage"}, "rust/shim/src/extractor_shim/config.rs": {"codex default"}},
}
# Regions a promotion may also move: they follow the default's GPT version.
FOLLOWS_THE_VERSION = {"README.md": {"gpt versions"}, "evals/codex_shim.py": {"docstring"}}


@pytest.mark.parametrize("key,promoted", [(key, model) for key in ("claude", "openai")
                                          for model in CAT.family(key).installer_order[1:]])
def test_a_default_promotion_reaches_every_place_that_names_the_default(key, promoted):
    """Any model but today's default, whichever that is, promoted."""
    family = CAT.family(key)
    cat = dataclasses.replace(CAT, **{key: dataclasses.replace(family, default=promoted)})
    reached = {}
    for path in gen.FILES:
        new, changed = gen.render(path, _lines(path), cat)
        if changed:
            reached[path] = set(changed)
        assert gen.render(path, new, cat)[1] == [], path
        if key == "openai":
            _check_gpt_summaries(path, new, cat)
    for path, names in DEFAULT_SITES[key].items():
        assert names <= reached.get(path, set()), (path, names, reached.get(path))
    for path, names in reached.items():
        assert names <= DEFAULT_SITES[key].get(path, set()) | FOLLOWS_THE_VERSION.get(path, set()), (path, names)


# ── a catalogue edit reaches every copy, in one regeneration ────────────────


def _with_model(key: str, model_id: str):
    family = CAT.family(key)
    model = {"id": model_id, "label": "Example 9", "console": "a made-up model",
             "menu": "a made-up model", "guide": "a made-up model."}
    return dataclasses.replace(CAT, **{key: dataclasses.replace(family, models=family.models + (model,))})


def _reached(key: str, new_version: bool = False) -> dict[str, list[str]]:
    shim = "evals/claude_shim.py" if key == "claude" else "evals/codex_shim.py"
    autostart = "ops/install-shim-autostart" if key == "claude" else "ops/install-codex-shim-autostart"
    guide = ["models", f"{key} console list"] + (
        ["codex --model list", "gpt menu summary"] if key == "openai" else [])
    reached = {SH: ["lists", f"{key} menu"], PS: ["lists", f"{key} menu"], f"{autostart}.sh": ["help"],
               f"{autostart}.ps1": ["help"], GUIDE: guide, "frontend/src/lib/dreamer.ts": ["dreamer models"],
               "rust/daemon/harness/goldens/config-knobs.json": ["panel suggestions"], shim: ["/models"],
               "rust/shim/src/extractor_shim/config.rs": [f"{key} shim models"]}
    if new_version:  # README names the GPT versions offered
        reached["README.md"] = ["gpt versions"]
    return reached


@pytest.mark.parametrize("key,model_id,new_version", [
    ("claude", "claude-example-9", False),
    ("openai", "gpt-7-nova", True),
    ("openai", "gpt-6-nova", False),  # an earlier version's model, offered after a later one
])
def test_a_new_model_reaches_every_list_in_one_regeneration(key, model_id, new_version):
    cat = _with_model(key, model_id)
    reached = {}
    for path in gen.FILES:
        new, changed = gen.render(path, _lines(path), cat)
        if changed:
            reached[path] = changed
            # README names the new version (GPT-7), the rest the id
            assert (model_id if path != "README.md" else "GPT-7") in "\n".join(new), path
            # Without regenerating, the copy no longer matches.
            assert gen.render(path, new, CAT)[1], path
        if key == "openai":
            _check_gpt_summaries(path, new, cat)
        assert gen.render(path, new, cat)[1] == [], f"{path}: a second regeneration changed it again"
    assert {path: sorted(names) for path, names in reached.items()} == {
        path: sorted(names) for path, names in _reached(key, new_version).items()}
    # What a write then prints is every build and re-record, then the knob
    # pin: the same text, in the same order, as `--steps` after the command.
    assert gen.steps(set(reached)) == gen.steps()[2:]
    assert COMMAND in gen.steps()[1] and "test_config_knobs_golden.py" in gen.steps()[-1]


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
        b"[family.openai]", b'[[family.claude.model]]\r\nid = "claude-example-9"\r\nlabel = "Example 9"\r\n'
        b'console = "a made-up model"\r\nmenu = "a made-up model"\r\nguide = "a made-up model."\r\n\r\n'
        b"[family.openai]"))
    results = gen.plan(tmp_path)
    lines = gen.report(results)
    assert lines[-1] == f"Run `{COMMAND}`."
    assert f"{SH}: lists, claude menu differ from {gen.CATALOGUE}" in lines
    assert {line.split(":")[0] for line in lines[:-1]} == set(_reached("claude"))
    for result in results:
        assert result.data.count(b"\n") == result.data.count(b"\r\n"), result.path


# ── readers independent of the generator ────────────────────────────────────


def _ordered_family(models: list[str], prefix: str) -> list[str]:
    # claude-only / claude-fallback are modes, not models.
    return [m for m in models if m.startswith(prefix) and not m.endswith(("-only", "-fallback"))]


def _sh_list(name: str) -> list[str]:
    match = re.search(rf'(?m)^{name}="([^"]*)"$', _read(SH))
    assert match, f"{SH} has no {name}=\"...\" list"
    return match.group(1).split()


def _ps_list(name: str) -> list[str]:
    match = re.search(rf"(?ms)^\${name} = @\((.*?)\)$", _read(PS))
    assert match, f"{PS} has no ${name} = @(...) list"
    return re.findall(r'"([^"]+)"', match.group(1))


def _menu_block(text: str, start: str, end: str) -> str:
    assert start in text, start
    return text.replace("\r\n", "\n").split(start, 1)[1].split(end, 1)[0]


def _menu(rel: str, start: str, end: str) -> list[str]:
    """Names a menu offers, in order: `  N) name ...` lines."""
    return re.findall(r'(?m)^\s*(?:echo|Write-Host) "  \d+\) ([\w.-]+)', _menu_block(_read(rel), start, end))


def _autostart(rel: str, family: str) -> list[str]:
    # The help comment may wrap: read from the label to "(the list ...".
    match = re.search(rf"(?s)#\s+{family} models:(.*?)\(the list", _read(rel))
    assert match, f"{rel} has no '# {family} models: ... (the list ...)' help text"
    return re.findall(MODEL, match.group(1))


def _guide_section() -> str:
    text = _read(GUIDE)
    assert "\n## Extractor modes and dreamer models\n" in text
    return text.split("\n## Extractor modes and dreamer models\n", 1)[1].split("\n## ", 1)[0]


def _guide_entries(family: str) -> list[tuple[str, str]]:
    """(model, text) per `  - \\`model\\`: text` item under `- Family:`.
    One item per model: an id mentioned inside another item's prose does not
    count as an entry."""
    section = _guide_section()
    assert len(re.findall(rf"(?m)^- {family}:$", section)) == 1, f"dreaming.md names '- {family}:' twice"
    match = re.search(rf"(?m)^- {family}:\n((?:  .*\n)+)", section)
    assert match, f"dreaming.md has no '- {family}:' list"
    entries = re.findall(rf"(?m)^  - `({MODEL})`:(.*(?:\n    .*)*)", match.group(1))
    assert entries, f"dreaming.md's {family} list has no '  - `model`:' items"
    return entries


def _guide_default(family: str) -> str:
    defaults = [model for model, text in _guide_entries(family) if text.lstrip().startswith("the default")]
    assert len(defaults) == 1, f"dreaming.md's {family} list names {defaults} as the default"
    return defaults[0]


def _guide_modes() -> list[str]:
    return re.findall(r"(?m)^\| `([a-z-]+)` \|", _guide_section())


def _console_models() -> list[str]:
    block = _read("frontend/src/lib/dreamer.ts").split("export const DREAMER_MODELS = [", 1)[1].split("];", 1)[0]
    return re.findall(rf'id: "({MODEL})"', block)


def _panel_suggestions() -> list[str]:
    """The Extractor panel's suggestions: the knob table the daemon embeds
    (``rust/daemon/src/config_io.rs`` includes this file)."""
    knobs = json.loads(_read("rust/daemon/harness/goldens/config-knobs.json"))["knobs"]
    (item,) = [k["item"] for k in knobs if k["item"]["path"] == gen.KNOB]
    return [name for name in item["suggestions"] if re.fullmatch(MODEL, name)]


def _shim_models(rel: str) -> list[str]:
    block = _read(rel).split('"/v1/models", "/models"', 1)[1].split("])]", 1)[0]
    return re.findall(rf'"({MODEL})"', block)


def _native_models(kind: str) -> list[str]:
    block = re.search(rf"Self::{kind} => &\[(.*?)\]", _read("rust/shim/src/extractor_shim/config.rs"), re.S)
    assert block, f"native extractor has no {kind} model list"
    return re.findall(rf'"({MODEL})"', block.group(1))


@pytest.mark.parametrize("key,prefix,heading,menu,sh_name,ps_name,autostart,label,shim,kind", [
    ("claude", "claude-", "Claude", "Which Claude model", "CLAUDE_MODELS", "claudeModels",
     "ops/install-shim-autostart", "Claude", "evals/claude_shim.py", "Claude"),
    ("openai", "gpt-", "OpenAI", "Which GPT model", "OPENAI_MODELS", "openaiModels",
     "ops/install-codex-shim-autostart", "OpenAI", "evals/codex_shim.py", "Codex"),
])
def test_each_model_list_is_the_catalogue_in_its_order(key, prefix, heading, menu, sh_name, ps_name, autostart,
                                                       label, shim, kind):
    family = CAT.family(key)
    installer, console, shims = family.installer_order, family.ids, family.shims_order
    assert installer[0] == family.default
    sources = {
        f"{SH} {sh_name}": (_sh_list(sh_name), installer),
        f"{PS} ${ps_name}": (_ps_list(ps_name), installer),
        f"{SH} menu": (_menu(SH, f'echo "{menu}', 'step "Dreamer model'), installer),
        f"{PS} menu": (_menu(PS, f'Write-Host "{menu}', 'Step "Dreamer model'), installer),
        f"{autostart}.sh help": (_autostart(f"{autostart}.sh", label), installer),
        f"{autostart}.ps1 help": (_autostart(f"{autostart}.ps1", label), installer),
        GUIDE: ([model for model, _ in _guide_entries(heading)], installer),
        "dreamer.ts DREAMER_MODELS": (_ordered_family(_console_models(), prefix), console),
        "config-knobs extractor_model_override": (_ordered_family(_panel_suggestions(), prefix), console),
        f"{shim} /models": (_shim_models(shim), shims),
        f"native {kind} /models": (_native_models(kind), shims),
    }
    if key == "openai":
        sources[f"{GUIDE} installer summary"] = (_summary_ids(_read(GUIDE)), installer)
        sources["README.md GPT versions"] = (_readme_versions(_read("README.md")), _versions(installer))
    for where, (found, want) in sources.items():
        assert found == want, f"{where}: {found} is not {want}"


def _summary_ids(text: str) -> list[str]:
    """The guide's "It prompts for the GPT dreamer (...)" as ids, in order."""
    summary = re.search(r"It prompts for the GPT dreamer \((.*?)\)\.", " ".join(text.split()))
    return [f"gpt-{version}-{name.lower()}" for group in summary.group(1).split(", ")
            for version, names in [group.removeprefix("GPT-").split(" ", 1)] for name in names.split(" / ")]


def _readme_versions(text: str) -> list[str]:
    versions = re.search(r"ChatGPT plan: (.*?) \(`gpt-", " ".join(text.split()))
    return re.findall(r"GPT-([\d.]+)", versions.group(1))


def _versions(models: list[str]) -> list[str]:
    return list(dict.fromkeys(m.split("-")[1] for m in models))


def _check_gpt_summaries(path: str, lines: list[str], cat) -> None:
    """The independent readers agree with a regenerated copy too."""
    if path == GUIDE:
        assert _summary_ids("\n".join(lines)) == cat.openai.installer_order
    if path == "README.md":
        assert _readme_versions("\n".join(lines)) == _versions(cat.openai.installer_order)


def _one(pattern: str, rel: str) -> str:
    match = re.search(pattern, _read(rel))
    assert match, f"{rel}: no match for {pattern!r}"
    return match.group(1)


# Maintainer decisions: claude-opus-5-5 promoted 2026-09-29 on the paired
# ladder gate (evals/results/ladder-opus55-paired-verdict-threshold.json);
# gpt-5.6-terra stays until a ladder run measures GPT-6. A default moves only
# with a measured ladder run, recorded here and in the catalogue's
# default_decision.
@pytest.mark.parametrize("family,prefix,sh_autostart,ps_autostart,default", [
    ("Claude", "claude-", "ops/install-shim-autostart.sh", "ops/install-shim-autostart.ps1",
     "claude-opus-5-5"),
    ("OpenAI", "gpt-", "ops/install-codex-shim-autostart.sh",
     "ops/install-codex-shim-autostart.ps1", "gpt-5.6-terra"),
])
def test_every_place_names_the_same_default(family, prefix, sh_autostart, ps_autostart, default):
    """A default is promoted in one change: the catalogue with its recorded
    decision, the autostart scripts' own default, the installers' menu entry
    1 (Enter) and non-interactive choice, the guide's '(the default' model,
    and the shims' launch defaults all agree."""
    key = "claude" if family == "Claude" else "openai"
    assert CAT.family(key).default == default and default in CAT.family(key).decision
    shim_prefix = "CLAUDE" if key == "claude" else "CODEX"
    native = (r'Kind::Claude if managed => "([^"]+)"' if key == "claude" else r'Kind::Codex => "([^"]+)"')
    installer = "ops/install-shim-autostart" if key == "claude" else "ops/install-codex-shim-autostart"
    names = {
        f"{sh_autostart} MODEL=": _one(rf'(?m)^MODEL="({prefix}[^"]+)"$', sh_autostart),
        f"{ps_autostart} $Model =": _one(rf'\[string\]\$Model = "({prefix}[^"]+)"', ps_autostart),
        # (?!only|fallback): the extractor-mode menu's "1) claude-only" is a mode.
        f"{SH} menu 1)": _one(rf'(?m)^\s*echo "  1\) ({prefix}(?!only\b|fallback\b)[\w.-]+)', SH),
        f"{PS} menu 1)": _one(rf'(?m)^\s*Write-Host "  1\) ({prefix}(?!only\b|fallback\b)[\w.-]+)', PS),
        f"{SH} non-interactive": _one(rf'(?m)^\s*else\n\s*MODEL=({prefix}[\w.-]+)\n', SH),
        f"{PS} non-interactive": _one(rf'\}} else \{{\r?\n\s*\$Model = "({prefix}[\w.-]+)"', PS),
        GUIDE: _guide_default(family),
        # the fallback an empty --model (installer pass-through) lands on
        f"{sh_autostart} empty --model": _one(rf'(?m)^\[ -n "\$MODEL" \] \|\| MODEL="({prefix}[^"]+)"$',
                                              sh_autostart),
        "ops/shim_autostart.py": _one(rf'"installer": "{installer}",\s*"defaults": \{{[^}}]*?"model": "([^"]+)"',
                                      "ops/shim_autostart.py"),
        "ops/.env.example": _one(rf"(?m)^#PSEUDOLIFE_{shim_prefix}_SHIM_MODEL=(\S+)$", "ops/.env.example"),
        "native shim launch default": _one(native, "rust/shim/src/extractor_shim/config.rs"),
    }
    if key == "openai":  # the Python Claude shim's claude-sonnet-5 is the unmanaged launch default, not this
        names["evals/codex_shim.py --model"] = _one(r'add_argument\("--model", default="([^"]+)"\)',
                                                    "evals/codex_shim.py")
    assert set(names.values()) == {default}, names


def _validate_set(rel: str) -> list[str]:
    params = _read(rel).split("param(", 1)[1].split("[string]$Extractor", 1)[0]
    return re.findall(r'"([a-z-]*)"', params.split("[ValidateSet(", 1)[1])


def test_the_extractor_mode_list_is_one_list():
    modes = CAT.mode_ids
    assert {"sidecar", "claude-only", "endpoint"} <= set(modes)
    usage = _read(SH).split("# >>> usage >>>", 1)[1].split("# <<< usage <<<", 1)[0]
    header = _read(PS).split("param(", 1)[0]
    listed = lambda text: re.findall(r"(?m)^#   ([a-z][a-z-]*[a-z]) {2,}\S", text.split(  # noqa: E731
        "# Extractor modes (spec:", 1)[1].split("# The earlier spellings", 1)[0])
    state = _read("rust/shim/src/cli/installer/state.rs").split("const MODES:", 1)[1].split("];", 1)[0]
    sources = {
        f"{SH} EXTRACTOR_MODES": (_sh_list("EXTRACTOR_MODES"), modes),
        f"{PS} $extractorModes": (_ps_list("extractorModes"), modes),
        f"{SH} menu": (_menu(SH, 'echo "Which dream extractor', "\nfi\n"), list(CAT.menu_order)),
        f"{PS} menu": (_menu(PS, 'Write-Host "Which dream extractor', "\n}\n"), list(CAT.menu_order)),
        f"{SH} usage": (listed(usage), list(CAT.usage_order)),
        f"{PS} header": (listed(header), list(CAT.usage_order)),
        f"{PS} -Extractor ValidateSet": (_validate_set(PS), ["", *modes, *CAT.aliases]),
        "ops/install.ps1 -Extractor ValidateSet": (_validate_set("ops/install.ps1"), ["", *modes, *CAT.aliases]),
        GUIDE: (_guide_modes(), modes),
        "rust/shim/src/cli/installer/state.rs MODES": (re.findall(r'"([a-z-]+)"', state), modes),
    }
    for where, (found, want) in sources.items():
        assert found == want, f"{where}: {found} is not {want}"


@pytest.mark.parametrize("old,mode", [("sonnet-only", "claude-only"), ("sonnet-fallback", "claude-fallback"),
                                      ("codex-only", "openai-only"), ("codex-fallback", "openai-fallback")])
def test_the_old_mode_names_survive_only_as_aliases(old, mode):
    """The model-era names stay accepted (both installers, and both
    -Extractor ValidateSets) but are listed nowhere as modes."""
    assert CAT.aliases[old] == mode
    assert f"    {old}) extractor_alias={mode} ;;" in _read(SH)
    assert f'"{old}" = "{mode}"' in _read(PS)
    assert old in _validate_set(PS) and old in _validate_set("ops/install.ps1")
    assert old not in _sh_list("EXTRACTOR_MODES")
    assert old not in _ps_list("extractorModes")
    assert old not in _guide_modes()
    assert old not in CAT.mode_ids


# (installer, block start, block end, offered line, chosen line, Enter line)
_SH_MENU = (r'(?m)^\s*echo "  (\d+)\) ([\w.-]+)',
            r'(?m)^\s*(?:""\|)?(\d+)\) (?:MODEL|EXTRACTOR)=([\w.-]+) ;;',
            r'(?m)^\s*""\|(\d+)\) (?:MODEL|EXTRACTOR)=([\w.-]+) ;;')
_PS_MENU = (r'(?m)^\s*Write-Host "  (\d+)\) ([\w.-]+)',
            r'(?m)^\s*"(\d+)" \{ \$(?:Model|Extractor) = "([\w.-]+)" \}',
            r'(?m)^\s*(?:\{ \$_ -in "", "(\d+)" \}|""()) \{ \$(?:Model|Extractor) = "([\w.-]+)" \}')
_MENUS = [
    (SH, _SH_MENU, 'echo "Which dream extractor', "\nfi\n", "sidecar"),
    (SH, _SH_MENU, 'echo "Which Claude model', 'step "Dreamer model', "claude-opus-5-5"),
    (SH, _SH_MENU, 'echo "Which GPT model', 'step "Dreamer model', "gpt-5.6-terra"),
    (PS, _PS_MENU, 'Write-Host "Which dream extractor', "\n}\n", "sidecar"),
    (PS, _PS_MENU, 'Write-Host "Which Claude model', 'Step "Dreamer model', "claude-opus-5-5"),
    (PS, _PS_MENU, 'Write-Host "Which GPT model', 'Step "Dreamer model', "gpt-5.6-terra"),
]


@pytest.mark.parametrize("rel,patterns,start,end,enter", _MENUS,
                         ids=lambda v: v if isinstance(v, str) and "Which" in v else None)
def test_each_menu_number_picks_the_name_it_shows(rel, patterns, start, end, enter):
    """A menu line `N) name` and the case arm for N must name the same thing,
    and Enter must pick what the prompt says, so reordering a menu cannot
    leave the number a user types pointing at a different model."""
    offered_pat, chosen_pat, enter_pat = patterns
    block = _menu_block(_read(rel), start, end)
    offered = dict(re.findall(offered_pat, block))
    chosen = dict(re.findall(chosen_pat, block))
    [pick] = re.findall(enter_pat, block)
    if pick[0]:  # PowerShell's `{ $_ -in "", "1" }` arm is choice 1 too
        chosen.setdefault(pick[0], pick[-1])
    assert offered and offered == chosen, (rel, start, offered, chosen)
    assert pick[-1] == enter, (rel, start, pick)
    number = next(n for n, name in offered.items() if name == enter)
    assert re.search(rf"Choose [\d/-]+ \(Enter = {number}\b", block), (rel, start, number)
