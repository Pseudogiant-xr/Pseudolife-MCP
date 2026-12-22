"""Rust tests that could pass, or sit ignored, without testing anything.

A test that finds its database missing and returns counts as passed, and an
``#[ignore]`` test nobody asks for never runs; 42 database tests did the
first for weeks (#2504). ``problems`` reads the Rust source and names:

* **a bank variable read any other way than to panic without it.** A
  ``*_DSN`` or ``*DATABASE_URL`` variable is read as
  ``var("X").expect(...)`` (or ``unwrap``, with ``ok`` and ``filter``
  between), so a test that needs it fails without it, unless it is ignored.
  ``OPTIONAL`` holds the older variables whose tests still return instead;
  each test that takes one must be in a selection;
* **an ignored test no harness runs**, whatever its reason: one in no
  selection that runs ignored tests, and that no other test starts by name;
* **a test that gives up early** and is in no selection: ``let ... else``
  or a ``None`` or ``Err`` arm that returns, an ``if`` on an environment
  variable that returns, or a block that prints and returns, at any depth.

``KNOWN`` accepts single tests, each with a reason. Two early returns are not
giving up: a block that asserts something, and one under a variable some Rust
source hands to a child, since that is how a child process fixture returns
when its parent did not start it. A bare ``if condition { return; }`` is not
judged, because re-executed child tests are written the same way.

Comments and the text of strings are dropped first, so naming a variable in
one is not reading it. Blocks are found by indentation, as rustfmt writes
them, which CI enforces.
"""
from __future__ import annotations

from dataclasses import dataclass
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
WORD = re.compile(r'"[\w:]+"')
FN = re.compile(r"^( *)(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\$?\w+)")  # $name in a macro
TEST = re.compile(r"^\s*#\[(?:tokio::)?test\b", re.M)
IGNORE = re.compile(r'#\[ignore(?:\s*=\s*"((?:[^"\\]|\\.)*)")?\s*\]')
BANK = r"(?:\w+_DSN|(?!PSEUDOLIFE_MCP_)\w*DATABASE_URL)"  # not the product's own setting
CALL = re.compile(r'(?<!\.)\b(\w+)\(\s*(?:"(\w+)"|([A-Z][A-Z0-9_]*))\s*[,)]')
PANICS = re.compile(r"\s*(?:\.ok\(\)\s*|\.filter\([^;{}]*?\)\s*(?=\.))*\.(?:expect\(|unwrap\(\))")
CONST = re.compile(r'\bconst ([A-Z][A-Z0-9_]*): &(?:\'static )?str =\s*"(\w+)"')
INLINE_MOD = re.compile(r"^( *)(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*\{")
PATH_MOD = re.compile(r'#\[path\s*=\s*"([^"]+)"\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;')
RETURN = re.compile(r"(?:^|=> |\{ )return\b\s*(?:[;,}]|$)")
SEPARATE = re.compile(r"\|[^|]*\|\s*(?:async\s+)?(?:move\s+)?\{$|\basync(?:\s+move)?\s*\{$|\bfn\b")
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
    def ignored(self) -> bool:
        return bool(IGNORE.search(self.attributes))


def indent_of(line: str) -> int:
    return len(line) - len(line.lstrip())


def functions(text: str) -> list[Function]:
    """Each function of a file with its inline module path and attributes."""
    original, lines = text.splitlines(), code(text)[0].splitlines()
    found, modules = [], []
    for index, line in enumerate(lines):
        if line.strip():
            while modules and indent_of(line) <= modules[-1][0]:
                modules.pop()
        if outer := INLINE_MOD.match(line):
            if not line.rstrip().endswith("}"):
                modules.append((len(outer[1]), outer[2]))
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
        kept = [original[n] for n in range(start, index) if lines[n].strip()]
        found.append(Function(match[2], tuple(name for _, name in modules), "\n".join(kept),
                              tuple(lines[index:end + 1]), len(match[1])))
    return found


def named(code_text: str, constants: dict[str, str]):
    """Each (function called, variable) whose first argument names one, with
    where the call's argument ends."""
    for match in CALL.finditer(code_text):
        yield match[1], match[2] or constants.get(match[3], match[3]), match.end()


def reads(code_text: str, constants: dict[str, str]) -> set[str]:
    return {name for call, name, _ in named(code_text, constants) if call in ("var", "var_os")}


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


def gives_up(test: Function, constants: dict[str, str], given: set[str]) -> str | None:
    """How ``test`` returns early because something is missing, or None."""
    lines = test.lines
    for index, line in enumerate(lines):
        if not RETURN.search(line.strip()):
            continue
        # The blocks around it, innermost first: the line that opens each, and
        # the statement or arm that line ends.
        around, depth = [], indent_of(line) + (0 if re.match(r"\s*return\b", line) else 1)
        for above in range(index if depth > indent_of(line) else index - 1, 0, -1):
            text = lines[above]
            if text.strip() and indent_of(text) < depth and indent_of(text) > test.indent \
                    and (text.rstrip().endswith("{") or above == index):
                first = above
                while re.match(r"\s*(?:[)\]}.&|{?]|else\b)", lines[first]) and first > 1:
                    level = indent_of(lines[first])
                    first = next((n for n in range(first - 1, 0, -1)
                                  if lines[n].strip() and indent_of(lines[n]) <= level), 1)
                around.append((above, " ".join(part.strip() for part in lines[first:above + 1])))
                depth = indent_of(text)
        if not around or any(SEPARATE.search(lines[above].rstrip()) for above, _ in around):
            continue
        if any(reads(head, constants) & given for _, head in around):
            continue
        opener, head = around[0]
        block = lines[opener + 1:index]
        if any(CHECKS.search(part) for part in block):
            continue
        missing = reads(head, constants)
        absent = re.match(r"let\b.*\belse \{", head) or re.match(r"(?:None|Err\(.*?\))(?: \| .*)? => ", lines[opener].strip())
        if absent or missing or any(PRINTS.match(part) for part in block):
            missing = missing.union(*(reads(outer, constants) for _, outer in around))
            return f"returns early {'without ' + ', '.join(sorted(missing)) if missing else f'at `{head[:90]}`'}"
    return None


class Crate:
    """One crate's Rust sources with each file's module path."""

    def __init__(self, name: str, root: Path):
        self.name, self.root = name, root
        self.files = {path: path.read_text(encoding="utf-8")
                      for folder in ("src", "tests") for path in sorted((root / folder).rglob("*.rs"))}
        self.included = {(path.parent / target).resolve(): (path, name)
                         for path, text in self.files.items() for target, name in PATH_MOD.findall(text)}

    def module(self, path: Path) -> tuple[str, ...]:
        """The file's module path as libtest prints it; an integration
        test's starts with its executable's name."""
        if path.resolve() in self.included:
            parent, name = self.included[path.resolve()]
            return (*self.module(parent), name)
        parts = list(path.relative_to(self.root).with_suffix("").parts)
        if parts[0] == "src":
            parts = parts[1:]
        if parts[-1] in ("main", "lib", "mod"):
            parts.pop()
        return tuple(parts)


def crates() -> list[Crate]:
    return [Crate(name, root) for name, root in CRATES.items()]


def bank_reads(text: str) -> list[tuple[str, str]]:
    """(variable, why) for each bank variable a file takes without panicking
    when it is missing; giving one to a child or unsetting it is no read."""
    stripped = code(text)[0]
    found = []
    for call, name, end in named(stripped, dict(CONST.findall(stripped))):
        if not re.fullmatch(BANK, name):
            continue
        if call not in ("var", "var_os"):
            found.append((name, f"passed to `{call}`"))
        elif not PANICS.match(stripped, end):
            found.append((name, "read without `.expect(...)`"))
    return found


@dataclass(frozen=True)
class Suspect:
    why: str
    ignored: bool


def scan(sources: list[Crate]) -> tuple[dict[str, Suspect], dict[str, str]]:
    """The tests that need a harness, as "<crate> <test path>", and the bank
    reads that would let a test pass without its bank."""
    texts = [text for crate in sources for text in crate.files.values()]
    given = handed_to_children(texts)
    started = {word.split("::")[-1] for text in texts for each in code(text)[1]
               if WORD.fullmatch(each) for word in [each.strip('"')]}
    tests, loose = {}, {}
    for crate in sources:
        parsed = {path: functions(text) for path, text in crate.files.items()}
        constants = {path: dict(CONST.findall(code(text)[0])) for path, text in crate.files.items()}
        # Functions that hand out an optional bank, by name: a test that calls
        # one, however it spells the path, needs a selection.
        optional = {fn.name for path, all_functions in parsed.items() for fn in all_functions
                    if not fn.is_test and reads(fn.body, constants[path]) & set(OPTIONAL)}
        takes = re.compile(rf"(?<![.\w])(?:{'|'.join(sorted(optional)) or '(?!)'})\(")
        for path, text in crate.files.items():
            module = "::".join(crate.module(path))
            for name, why in bank_reads(text):
                if name not in OPTIONAL and (crate.name, module, name) not in PRODUCT:
                    loose[f"{crate.name} {module} {name}"] = why
            for fn in parsed[path]:
                if not fn.is_test:
                    continue
                if fn.ignored:
                    reason = IGNORE.search(fn.attributes)[1]
                    why = None if fn.name in started else f"is ignored: {reason or 'no reason given'}"
                elif banks := reads(fn.body, constants[path]) & set(OPTIONAL):
                    why = f"returns without {', '.join(sorted(banks))}"
                elif takes.search(fn.body):
                    why = "returns without its bank"
                else:
                    why = gives_up(fn, constants[path], given)
                if why:
                    test = "::".join((*crate.module(path), *fn.module, fn.name))
                    tests[f"{crate.name} {test}"] = Suspect(why, fn.ignored)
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
    found = {name: f"{suspect.why}, and no harness runs it: add it to a selection "
                   "(database_tests.py for a database test)"
             for name, suspect in tests.items()
             if name not in KNOWN and not selected(name, suspect.ignored)}
    return found | {name: f"{why}: a test without its bank must fail, so read it with "
                          '`std::env::var("...").expect("...")` and mark the test `#[ignore]`'
                    for name, why in loose.items()}
