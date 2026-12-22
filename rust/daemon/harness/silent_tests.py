"""Rust tests that could pass, or sit ignored, without testing anything.

A test that finds its database missing and returns counts as passed, and an
``#[ignore]`` test nobody asks for never runs; 42 database tests did the
first for weeks (#2504). ``problems`` reads the Rust source and refuses:

1. **A bank variable named anywhere but where it is safe.** The name of a
   ``*_DSN`` or ``*DATABASE_URL`` variable may stand in ``var("X")`` followed
   at once by ``expect`` or ``unwrap`` (``ok`` and ``filter`` may come
   between), so that a missing bank panics, or in a call that gives it to a
   child, clears it or looks for it in a text (``MENTIONS``). A constant, a
   list or a wrapper that holds it is refused, because the read it leads to
   cannot be judged here. ``OPTIONAL`` lists the older variables whose tests
   return without them, and their harness.
2. **A test that takes a bank and is in no selection.** A test takes one when
   it, or a function it calls, however deep, reads a bank variable.
3. **An ignored test no harness runs as ignored**, unless a test of its crate
   starts it with ``--ignored`` by its exact path.
4. **A test that gives up early** and is in no selection: ``return`` in the
   ``else`` of a ``let``, in a ``None`` or ``Err`` arm (or ``_`` beside a
   ``Some`` or ``Ok`` one), under an unset environment variable, or after
   printing a line.

``KNOWN`` accepts single tests, each with a reason.

What it does not see, so review has to: a bank variable of another name or
one put together at run time; a call through a method, a closure or a macro;
an early return inside a closure or an ``async`` block, or under a bare
``if`` that prints nothing, which is also how a test that runs itself again
as a child is written; ``#[cfg_attr(..., ignore)]``. A return under a variable
some Rust source hands to a child, or in a block that asserts something, is
not giving up.

Comments and the text of strings are dropped first. Blocks are found by
indentation, as rustfmt writes them, which CI enforces.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from functools import lru_cache
from pathlib import Path
import re

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
CRATES = {"daemon": REPO / "rust" / "daemon", "client": REPO / "rust" / "shim"}

# A comment, a raw string, a string or a character.
LEXEME = re.compile(
    r'//[^\n]*|/\*.*?\*/|\bb?r(?P<hash>#*)".*?"(?P=hash)|b?"(?:[^"\\]|\\.)*"'
    r"|'(?:[^'\\\n]|\\(?:x\w\w|u\{\w+\}|.))'", re.S)
WORD = re.compile(r'"[\w:-]+"')
FN = re.compile(r"^( *)(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\$?\w+)")  # $name in a macro
SCOPE = re.compile(r"^( *)(?:(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)|impl\b(?:<[^{]*?>)?\s+(?:[\w:<>, ']+\s+for\s+)?(?:\w+::)*(\w+)[^{]*)\s*\{")
TEST = re.compile(r"^\s*#\[(?:tokio::)?test\b", re.M)
IGNORE = re.compile(r'#\[ignore(?:\s*=\s*"((?:[^"\\]|\\.)*)")?\s*\]', re.S)
BANK = re.compile(r'"(\w+_DSN|(?!PSEUDOLIFE_MCP_)\w*DATABASE_URL)"')  # not the product's own setting
READ = re.compile(r'\bvar(?:_os)?\(\s*(?:"(\w+)"|([A-Z][A-Z0-9_]*))\s*\)')
PANICS = re.compile(r"\s*\)\s*(?:\.ok\(\)\s*|\.filter\([^;{}]*?\)\s*(?=\.))*\.(?:expect\(|unwrap\(\))")
MENTIONS = re.compile(r"(?:\.(?:env|env_remove|contains|expect)|\b(?:set_var|remove_var))\(\s*$")
CONST = re.compile(r'\b(?:const|static) ([A-Z][A-Z0-9_]*): &(?:\'static )?str =\s*"(\w+)"')
PATH_MOD = re.compile(r'#\[path\s*=\s*"([^"]+)"\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;')
TEST_MOD = re.compile(r"#\[cfg\((?:all\()?test\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)")
CALL = re.compile(r"(?<![\w.])((?:\w+::)*)(\w+)(?:::<[^()]*>)?\(")
RETURN = re.compile(r"(?:^|=> |\{ )return\b\s*(?:Ok\(\(\)\)\s*)?(?:[;,}]|$)")
SEPARATE = re.compile(r"\|[^|]*\|\s*(?:async\s+)?(?:move\s+)?\{$|\basync(?:\s+move)?\s*\{$|\bfn\b")
ABSENT = re.compile(r"(?:None|Err\(.*?\))(?: \| .*)? =>")
PRINTS = re.compile(r"^\s*e?println!")
CHECKS = re.compile(r"\b(?:debug_)?assert(?:_\w+)?!|\bpanic!")

# Bank variables whose tests return when they are unset, and the harness
# scripts that set them. New tests take none of these (database_tests.py).
OPTIONAL = {
    "PL_SHADOW_REFRESH_DSN": "startup_ci.py",
    "PL_PGS_WRITER_GUARD_DSN": "startup_ci.py",
    "PL_PGS_MUTATION_DSN": "startup_ci.py",
    "PL_PGS_STARTUP_DSN": "startup_cases.py",
    "PL_PGS_CLOCK_RETRY_DSN": "clock_retry_cases.py",
    "PL_W1A_OPEN_DSN": "schema_cases.py",
}
# Product code that reads a bank variable and answers without it.
PRODUCT = {("client", "cli::doctor", "PSEUDOLIFE_TEST_DATABASE_URL")}

# Tests that give up early, or are ignored, with no harness of CI's behind
# them: "<crate> <test>" and why that is accepted. A database test needs a
# selection instead (database_tests.py).
KNOWN: dict[str, str] = {
    # Run by hand, or with a tool: nothing here reaches CI.
    "daemon config_io::tests::record_config_knobs": "compares its golden, and returns when nothing changed",
    "daemon dream::run::stall_tests::dump_the_golden_answers": "writes the golden a deliberate update asks for",
    "daemon read::cortex_search::tests::differential_cases_from_harness":
        "w2d_cortex_check.py, by hand on a captured query set (rust/ci/coverage_plan.py)",
    "daemon storage::tls_tests::disposable_postgres_tls_matrix": "pg_tls.py, by hand on its own TLS servers",
    "client cli::update::postgres::tests::"
    "a_real_container_moves_to_the_release_definition_and_a_failed_one_is_restored":
        "by hand on a real Docker host (#2170)",
    "client cli::update::postgres::tests::"
    "a_real_host_moves_once_per_release_and_never_across_collation_libraries":
        "by hand on a real Docker host (#2224)",
    "client setup::codex::marketplace::tests::a_real_codex_pins_its_marketplace_to_the_release":
        "by hand with a real Codex CLI",
    "client tests::setup_codex::python_plan_parity_fixture": "compared with the retired Python client; nothing starts it",
    "client cli::update::clients::tests::a_real_codex_reapproves_the_hooks_a_release_update_moved":
        "by hand with a real Codex CLI",
    "client tests::setup_codex::installed_codex_round_trip_preserves_foreign_configuration":
        "by hand with a real Codex CLI",
    "client tests::board_t3_exec::live_probe_the_installed_cli_sends_the_notice_to_the_named_thread":
        "by hand with T3 Code running",
    "client cli::connect::user_env::registry_tests::"
    "the_registry_backend_writes_reads_back_and_broadcasts_a_user_value":
        "by hand on a Windows dev machine: it writes the real user environment",
    "client cli::update::unattended::schedule::reschedule::real_tests::"
    "a_real_schedule_reads_back_and_is_re_created_against_a_new_url":
        "by hand on a dev machine: it creates a real schedule",
    "client cli::update::tests::github_discovery_handles_network_failures_and_redirects_over_loopback":
        "by hand on the dev machines",
    "client cli::migrate_flat::docker_tests::the_runner_hands_over_stderr_before_the_child_exits":
        "by hand on each system (#2116)",
    "client cli::migrate_flat::docker_tests::a_stalled_sink_does_not_hold_up_the_timeout":
        "by hand on Unix (#2116)",
    "daemon graph_insight::tests::graph_insight_bank_scale_timing": "a timing run, by hand",
    "daemon read::rerank::tests::rerank_dump": "w2d_rerank_check.py, by hand with a real model",
    "daemon slots::tests::full_docs_corpus": "by hand with the full golden gen_w2e_slots_goldens.py writes",
    "daemon stores::cortex_write::tests::a_shorter_value_that_reorders_its_numbers_is_not_an_echo":
        "a known defect's test, ignored until #2357 is fixed",
    # Started as ignored by another test, which takes the name from elsewhere.
    "client cli::expose::tailscale::tests::wedge_helper": "started through WEDGE_HELPER",
    "client cli::update::clients::tests::native_client_suspend_driver":
        "started through assert_suspend_preserves_budget",
    "client cli::update::tests::native_update_suspend_driver": "started through assert_suspend_preserves_budget",
    # Checks an account or a system can make impossible; hosted runners can.
    "daemon document_roots::tests::a_file_below_an_unsearchable_folder_is_named_unreadable": "root reads any folder",
    "daemon document_roots::tests::the_unsearchable_folder_is_the_one_named": "root reads any folder",
    "daemon documents::tests::a_folder_the_daemon_cannot_search_is_named_as_a_folder": "root reads any folder",
    "daemon documents::tests::an_unreadable_file_is_named_with_its_fix": "root reads any file",
    "client cli::restore_cli::docker_backup::tests::"
    "a_data_directory_that_cannot_be_listed_protects_nothing_known": "root lists any folder",
    "client tests::setup_private_file_recovery::removal::tests::"
    "review_exclusive_restore_failure_never_leaves_an_extra_link": "root writes to a read-only folder",
    "client runtime::prune::tests::a_nondumpable_linux_process_is_liveness_evidence_not_a_refusal":
        "root reads any process",
    "client runtime::prune::tests::a_nondumpable_linux_process_leaves_removal_to_the_usage_lock":
        "root reads any process",
    "client tests::cli_backup_contract::device_members_roundtrip_when_mknod_is_permitted":
        "creating device files needs a right; in CI a missing one fails",
    "client tests::setup_codex::linked_codex_home_resolves_before_private_writes":
        "creating links on Windows needs a right",
    "client tests::setup_codex::"
    "symlinked_config_uses_the_original_home_for_verification_and_rollback":
        "creating links on Windows needs a right",
}


@lru_cache(maxsize=None)
def code(text: str) -> tuple[str, list[str]]:
    """``text`` with its comments and strings blanked, line for line, and the
    strings. A string of one word stays: a variable or a test name."""
    strings = []

    def blank(match):
        lexeme = match[0]
        if lexeme.startswith("/"):
            return re.sub(r"[^\n]", " ", lexeme)
        strings.append(lexeme)
        # The lines a long string runs over must not read as the end of a block.
        return lexeme if WORD.fullmatch(lexeme) else '""' + ("\n" + " " * 200) * lexeme.count("\n")
    return LEXEME.sub(blank, text), strings


@dataclass(frozen=True)
class Function:
    name: str
    module: tuple[str, ...]
    owner: str  # the type of the impl it stands in, or ""
    attributes: str
    lines: tuple[str, ...]
    indent: int

    @property
    def body(self) -> str:
        return "\n".join(self.lines)

    @property
    def is_test(self) -> bool:
        return bool(TEST.search(self.attributes))

    @property
    def ignored(self) -> re.Match | None:
        return IGNORE.search(self.attributes)


def indent_of(line: str) -> int:
    return len(line) - len(line.lstrip())


def functions(text: str) -> list[Function]:
    """Each function of a file with its inline module path and attributes."""
    original, lines = text.splitlines(), code(text)[0].splitlines()
    found, scopes = [], []
    for index, line in enumerate(lines):
        if line.strip():
            while scopes and indent_of(line) <= scopes[-1][0]:
                scopes.pop()
        if outer := SCOPE.match(line):
            if not line.rstrip().endswith("}"):
                scopes.append((len(outer[1]), outer[2], outer[3]))
            continue
        match = FN.match(line)
        if not match:
            continue
        end = index
        if not line.rstrip().endswith("}"):
            end = next((later for later in range(index + 1, len(lines)) if lines[later] == match[1] + "}"), index)
        # The attributes above it: back to the end of the item before.
        start = index
        while start and not re.search(r"[;{}]\s*$", lines[start - 1]) and not lines[start - 1].endswith("},"):
            start -= 1
        kept = [original[n] for n in range(start, index) if not original[n].lstrip().startswith("//")]
        found.append(Function(match[2], tuple(name for _, name, _ in scopes if name),
                              next((owner for _, _, owner in reversed(scopes) if owner), ""),
                              "\n".join(kept), tuple(lines[index:end + 1]), len(match[1])))
    return found


def reads(code_text: str, constants: dict[str, str]) -> set[str]:
    """The environment variables read by name, or by a constant of the file."""
    return {name or constants.get(constant, constant) for name, constant in READ.findall(code_text)}


def handed_to_children(sources: list[str]) -> set[str]:
    """Variables some Rust code names other than to read or unset them: a
    test process sets them for a child it starts, directly or in a script."""
    given = set()
    for text in sources:
        stripped, strings = code(text)
        constants = dict(CONST.findall(stripped))
        rest = re.sub(r"\b(?:var|var_os|env_remove)\([^)]*\)", "", CONST.sub("", stripped))
        given |= set(re.findall(r'"([A-Z][A-Z0-9_]{4,})"', rest))
        given |= {value for name, value in constants.items() if re.search(rf"\b{name}\b", rest)}
        given |= {name for each in strings for name in re.findall(r"\b([A-Z][A-Z0-9_]{4,})='?\{", each)}
    return given


def enclosing(test: Function, index: int) -> list[tuple[int, str]]:
    """The blocks around line ``index``, innermost first: the line that opens
    each, and the statement or arm that line ends."""
    lines, around = test.lines, []
    depth = indent_of(lines[index]) + (0 if re.match(r"\s*return\b", lines[index]) else 1)
    for above in range(index if depth > indent_of(lines[index]) else index - 1, 0, -1):
        text = lines[above]
        if not text.strip() or indent_of(text) >= depth or indent_of(text) <= test.indent:
            continue
        if text.rstrip().endswith("{") or above == index:
            first = above
            while re.match(r"\s*(?:[)\]}.&|{?]|else\b)", lines[first]) and first > 1:
                level = indent_of(lines[first])
                first = next((n for n in range(first - 1, 0, -1)
                              if lines[n].strip() and indent_of(lines[n]) <= level), 1)
            around.append((above, " ".join(part.strip() for part in lines[first:above + 1])))
            depth = indent_of(text)
    return around


def is_absent(test: Function, opener: int, head: str) -> bool:
    """Whether this block runs because a value is missing."""
    line = test.lines[opener].strip()
    if re.match(r"let\b.*\belse \{", head) or ABSENT.match(line):
        return True
    if not line.startswith("_ =>"):
        return False
    level = indent_of(test.lines[opener])
    for above in range(opener - 1, 0, -1):  # its sibling arms
        text = test.lines[above]
        if text.strip() and indent_of(text) < level:
            return False
        if indent_of(text) == level and re.match(r"\s*(?:Some|Ok)\(", text):
            return True
    return False


def gives_up(test: Function, constants: dict[str, str], given: set[str]) -> str | None:
    """How ``test`` returns early because something is missing, or None."""
    for index, line in enumerate(test.lines):
        if not RETURN.search(line.strip()):
            continue
        around = enclosing(test, index)
        if any(SEPARATE.search(test.lines[opener].rstrip()) for opener, _ in around):
            continue
        if any(reads(head, constants) & given for _, head in around):
            continue
        for opener, head in around:
            block = test.lines[opener + 1:index]
            if any(CHECKS.search(part) for part in block):
                break
            missing = reads(head, constants)
            if is_absent(test, opener, head) or missing or any(PRINTS.match(part) for part in block):
                missing = missing.union(*(reads(outer, constants) for _, outer in around))
                return f"returns early {'without ' + ', '.join(sorted(missing)) if missing else f'at `{head[:90]}`'}"
    return None


@dataclass
class Crate:
    """One crate's Rust sources with each file's module path."""

    name: str
    root: Path
    files: dict[Path, str] = field(default_factory=dict)
    included: dict[Path, tuple[Path, str]] = field(default_factory=dict)

    def __post_init__(self):
        waiting = [path for folder in ("src", "tests") for path in sorted((self.root / folder).rglob("*.rs"))]
        while waiting:
            path = waiting.pop(0).resolve()
            if path in self.files or not path.is_file():
                continue
            self.files[path] = path.read_text(encoding="utf-8")
            for target, name in PATH_MOD.findall(self.files[path]):
                target = (path.parent / target).resolve()
                if path.parent.name != "bin":  # a second program's copy of a module
                    self.included.setdefault(target, (path, name))
                waiting.append(target)  # rust/shared/ too

    def module(self, path: Path) -> tuple[str, ...]:
        """The file's module path as libtest prints it; an integration
        test's starts with its executable's name."""
        if path in self.included:
            parent, name = self.included[path]
            return (*self.module(parent), name)
        parts = list(path.relative_to(self.root.resolve()).with_suffix("").parts)
        if parts[0] == "src":
            parts = parts[1:]
        if parts[-1] in ("main", "lib", "mod"):
            parts.pop()
        return tuple(parts)


    def test_modules(self) -> set[tuple[str, ...]]:
        """The modules compiled for tests only; product code takes no test
        bank, so a call into it leads to none."""
        return {(*self.module(path), name) for path, text in self.files.items()
                for name in TEST_MOD.findall(text)} | {("tests",)}


def crates() -> list[Crate]:
    return [Crate(name, root) for name, root in CRATES.items()]


def unsafe_names(text: str) -> list[tuple[str, str]]:
    """(variable, why) wherever a file names a bank variable and a missing
    bank might go unnoticed."""
    stripped, found = code(text)[0], []
    for match in BANK.finditer(stripped):
        before = stripped[max(0, match.start() - 300):match.start()]
        if MENTIONS.search(before):
            continue
        if not re.search(r"\bvar(?:_os)?\(\s*$", before):
            found.append((match[1], "named where its read cannot be judged"))
        elif not PANICS.match(stripped, match.end()):
            found.append((match[1], "read without `.expect(...)`"))
    return found


def imports(text: str) -> dict[str, tuple[str, ...]]:
    """Each name a file's ``use`` lines bring in, with the path it stands for
    (for a function, the modules it is in); globs aside."""
    found = {}

    def add(prefix, tree):
        for part in re.findall(r"(?:[\w:]+(?:::)?(?:\{(?:[^{}]|\{[^{}]*\})*\})?(?:\s+as\s+\w+)?)", tree):
            head, brace, inner = part.partition("{")
            path = [each for each in head.split(" as ")[0].strip().split("::") if each]
            if brace:
                add([*prefix, *path], inner[:-1])
            elif path:
                full = [each for each in (*prefix, *path) if each not in ("crate", "self", "super")]
                alias = part.split(" as ")[1].strip() if " as " in part else path[-1]
                # A type or a module keeps its own name; a function's modules come before it.
                found[alias] = tuple(full[:-1]) if full and full[-1][:1].islower() else tuple(full[-1:])
    for tree in re.findall(r"^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);", code(text)[0], re.M):
        add([], " ".join(tree.split()))
    return found


class Calls:
    """Which functions of one crate reach a bank variable, however deep."""

    def __init__(self, crate: Crate, parsed: dict[Path, list[Function]]):
        self.definitions: dict[str, list[tuple[Path, tuple[str, ...], Function]]] = {}
        self.banks: dict[int, set[str]] = {}
        test_modules = crate.test_modules()
        for path, all_functions in parsed.items():
            for fn in all_functions:
                scope = (*crate.module(path), *fn.module)
                if any(scope[:length] in test_modules for length in range(1, len(scope) + 1)):
                    self.definitions.setdefault(fn.name, []).append((path, scope, fn))
                product = {name for owner, module, name in PRODUCT
                           if (owner, module) == (crate.name, "::".join(crate.module(path)))}
                self.banks[id(fn)] = set(BANK.findall("\n".join(re.findall(r"\bvar(?:_os)?\([^)]*\)", fn.body)))) - product
        self.imports = {path: imports(text) for path, text in crate.files.items()}
        targets = {id(fn): [id(to) for to in self.called(path, (*crate.module(path), *fn.module), fn)]
                   for path, all_functions in parsed.items() for fn in all_functions}
        grown = True
        while grown:
            grown = False
            for caller, callees in targets.items():
                reached = set().union(*(self.banks[callee] for callee in callees)) - self.banks[caller]
                if reached:
                    self.banks[caller] |= reached
                    grown = True

    def called(self, path: Path, scope: tuple[str, ...], fn: Function) -> list[Function]:
        """The functions a body calls, by the names Rust would find: a bare
        name in this file, a module around it or a ``use`` of the file; a
        path by the modules or the type it ends with."""
        found = []
        for qualifier, name in set(CALL.findall(fn.body)):
            candidates = [each for each in self.definitions.get(name, ()) if each[2] is not fn]
            if not candidates:
                continue
            segments = tuple(part for part in qualifier.split("::") if part not in ("", "self", "super", "crate"))
            if segments == ("Self",):
                segments = (fn.owner,)
            if not segments:
                segments = self.imports[path].get(name, ())
                own = [each for each in candidates if not each[2].owner and each[0] == path]
                if own or not segments:
                    found += [to for _, module, to in own or candidates
                              if own or (not to.owner and scope[:len(module)] == module)]
                    continue
            segments = self.imports[path].get(segments[0], ()) + segments[1:] if segments[0] in self.imports[path] \
                else segments
            for _, module, to in candidates:
                names = (*module, to.owner) if to.owner else module
                if names[-len(segments):] == segments:
                    found.append(to)
        return found


@dataclass(frozen=True)
class Suspect:
    why: str
    ignored: bool


def started(crate: Crate, parsed: dict[Path, list[Function]]) -> set[str]:
    """The ignored tests a test of the crate starts, by exact path."""
    return {word.strip('"') for all_functions in parsed.values() for fn in all_functions
            if re.search(r'"--(?:include-)?ignored"', fn.body) for word in WORD.findall(fn.body)}


def scan(sources: list[Crate]) -> tuple[dict[str, Suspect], dict[str, str]]:
    """The tests that need a harness, as "<crate> <test path>", and the bank
    names that would let a test pass without its bank."""
    given = handed_to_children([text for crate in sources for text in crate.files.values()])
    tests, loose = {}, {}
    for crate in sources:
        parsed = {path: functions(text) for path, text in crate.files.items()}
        calls, launched = Calls(crate, parsed), started(crate, parsed)
        for path, text in crate.files.items():
            module = crate.module(path)
            for name, why in unsafe_names(text):
                if name not in OPTIONAL and (crate.name, "::".join(module), name) not in PRODUCT:
                    loose[f"{crate.name} {'::'.join(module)} {name}"] = why
            constants = dict(CONST.findall(code(text)[0]))
            for fn in parsed[path]:
                if not fn.is_test:
                    continue
                test = "::".join((*module, *fn.module, fn.name))
                # An integration test's own path has no executable in it.
                own = test.split("::", 2)[2] if module[:1] == ("tests",) and test.count("::") > 1 else test
                if fn.ignored and own in launched:
                    continue
                if banks := calls.banks[id(fn)]:
                    why = f"takes {', '.join(sorted(banks))}"
                elif fn.ignored:
                    why = f"is ignored: {fn.ignored[1] or 'no reason given'}"
                else:
                    why = gives_up(fn, constants, given)
                if why:
                    tests[f"{crate.name} {test}"] = Suspect(why, bool(fn.ignored))
    return tests, loose


# Tests a harness script starts by name without asking for ignored ones.
DRIVEN = {
    "storage::tests::db_open_once_for_state_compare": "schema_cases.py",
    "storage::tests::db_ensure_schema_once_for_state_compare": "test_schema_executor.py",
    "startup::tests::db_startup_inputs_dump": "startup_cases.py",
    "service::tests::db_clock_reseed_retry": "clock_retry_cases.py",
    "bank::startup_tests::db_seating_recovers_an_abandoned_writer_transaction": "startup_ci.py",
    "bank::startup_tests::db_hydration_preserves_rows_vectors_and_seating_stamps": "startup_ci.py",
}


def selected(name: str, ignored: bool) -> bool:
    """Whether a harness runs this test (a ``scan`` name) as it is marked: an
    ignored test runs only where the harness asks for ignored ones."""
    import database_tests
    import startup_ci
    from board import boundary
    crate, test = name.split(" ", 1)
    if test in (database_tests.CLIENT_TESTS if crate == "client" else database_tests.DAEMON_TESTS):
        return True
    if crate == "client":
        return False
    if ignored:
        return test in startup_ci.BANK_IDENTITY_CHECKS or any(
            test == each.test if each.exact else test.startswith(each.test)
            for each in boundary.SELECTIONS.values())
    return test in DRIVEN or test.startswith(startup_ci.SHADOW_DB_FILTERS)


def problems(tests: dict[str, Suspect], loose: dict[str, str]) -> dict[str, str]:
    found = {name: f"{suspect.why}, and no harness runs it{' as ignored' if suspect.ignored else ''}: add it to a "
                   "selection (database_tests.py for a database test)"
             for name, suspect in tests.items()
             if name not in KNOWN and not selected(name, suspect.ignored)}
    return found | {name: f"{why}: a test without its bank must fail, so read it with "
                          '`std::env::var("...").expect("...")`'
                    for name, why in loose.items()}
