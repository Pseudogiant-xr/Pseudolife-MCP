"""Rust tests that could pass, or sit ignored, without testing anything.

A test that finds its database missing and returns counts as passed, and an
``#[ignore]`` test nobody asks for never runs; 42 database tests did the
first for weeks (#2504). ``unselected`` reads the Rust source and names every
test that

* reads a bank variable (``*_DSN`` or ``*DATABASE_URL``), itself or through a
  function of its file;
* is ignored for want of a database, by its ``#[ignore]`` reason;
* gives up early, by ``let ... else { return }``, by an ``if`` on an
  environment variable that only returns, or by printing a line and
  returning,

and is in no selection a harness runs, nor in ``KNOWN`` with a reason. Not
every early return gives up. A child process fixture returns when its parent
did not start it, so a variable some Rust source hands to a child does not
count, and neither does a block that asserts something. A bare
``if condition { return; }`` is not judged: re-executed child tests are
written the same way.

It reads source as rustfmt writes it, which CI enforces.
"""
from __future__ import annotations

from dataclasses import dataclass
from functools import cached_property
from pathlib import Path
import re

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
CRATES = {"daemon": REPO / "rust" / "daemon", "client": REPO / "rust" / "shim"}

FN = re.compile(r"^( *)(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\w+)")
TEST = re.compile(r"^\s*#\[(?:tokio::)?test\b", re.M)
IGNORE = re.compile(r'#\[ignore(?:\s*=\s*"((?:[^"\\]|\\.)*)")?\s*\]')
FOR_A_BANK = re.compile(r"startup_ci|board\.boundary|\bdatabase\b(?! URL)|\bbank\b|PostgreSQL|_DSN\b")
# Not the product's own PSEUDOLIFE_MCP_DATABASE_URL: tests of how it is read
# name it, and no test takes a bank from it.
BANK_VARIABLE = re.compile(r"_DSN$|(?<!^PSEUDOLIFE_MCP_)DATABASE_URL$")
READ = re.compile(r'\bvar(?:_os)?\(\s*(?:"(\w+)"|([A-Z][A-Z0-9_]*))\s*\)')
CONST = re.compile(r'\bconst ([A-Z][A-Z0-9_]*): &str = "(\w+)"')
INLINE_MOD = re.compile(r"^( *)(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*\{")
PATH_MOD = re.compile(r'#\[path\s*=\s*"([^"]+)"\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;')

# Tests that give up early, or wait for a database, with no harness of CI's
# behind them: "<crate> <test>" and why that is accepted. A new entry needs a
# reason of the same kind; a database test needs a selection instead
# (database_tests.py).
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
    # Checks an account or a system can make impossible; hosted runners can.
    "daemon document_roots::tests::a_file_below_an_unsearchable_folder_is_named_unreadable": "root reads any folder",
    "daemon document_roots::tests::the_unsearchable_folder_is_the_one_named": "root reads any folder",
    "daemon documents::tests::a_folder_the_daemon_cannot_search_is_named_as_a_folder": "root reads any folder",
    "client cli::restore_cli::docker_backup::a_data_directory_that_cannot_be_listed_protects_nothing_known":
        "root lists any folder",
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


@dataclass(frozen=True)
class Function:
    name: str
    module: tuple[str, ...]
    attributes: str
    lines: tuple[str, ...]
    indent: int

    @cached_property
    def body(self) -> str:
        return "\n".join(self.lines)

    @property
    def is_test(self) -> bool:
        return bool(TEST.search(self.attributes))


def functions(text: str) -> list[Function]:
    """Each function of a file with its inline module path and attributes."""
    lines = text.splitlines()
    found, modules = [], []
    for index, line in enumerate(lines):
        indent = len(line) - len(line.lstrip())
        if line.strip():
            while modules and indent <= modules[-1][0]:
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
        # Attributes and comments directly above, an attribute's own lines included.
        start = index
        while start and lines[start - 1].strip() and lines[start - 1].strip() not in ("}", "};") \
                and len(lines[start - 1]) - len(lines[start - 1].lstrip()) >= indent \
                and not lines[start - 1].rstrip().endswith((";", "{", "},")):
            start -= 1
        found.append(Function(match[2], tuple(name for _, name in modules), "\n".join(lines[start:index]),
                              tuple(lines[index:end + 1]), indent))
    return found


def variables(code: str, constants: dict[str, str]) -> set[str]:
    """The environment variables ``code`` reads by name."""
    return {literal or constants.get(name, name) for literal, name in READ.findall(code)}


def handed_to_children(sources: list[str]) -> set[str]:
    """Variables some Rust code names other than to read or unset them: a
    test process sets them for a child it starts."""
    given = set()
    for text in sources:
        constants = dict(CONST.findall(text))
        rest = re.sub(r"^\s*(?://|#\[ignore\b).*$|\benv_remove\([^)]*\)", "",
                      CONST.sub("", READ.sub("", text)), flags=re.M)
        given |= set(re.findall(r'"([A-Z][A-Z0-9_]{4,})"', rest))
        given |= set(re.findall(r"\b([A-Z][A-Z0-9_]{4,})='?\{", rest))  # a child's launcher script
        given |= {value for name, value in constants.items() if re.search(rf"\b{name}\b", rest)}
    return given


def gives_up(test: Function, constants: dict[str, str], given: set[str]) -> str | None:
    """How ``test`` returns early because something is missing, or None."""
    base, lines = " " * (test.indent + 4), test.lines
    for index, line in enumerate(lines):
        if not line.startswith((base + "let ", base + "if ")):
            continue
        # The head runs to the line that opens the block at the statement's
        # own level; a `let` without an `else` block ends at its semicolon.
        is_let, stop = line.startswith(base + "let "), None
        for later in range(index, len(lines)):
            text = lines[later]
            own = later == index or (text.startswith(base) and not text.startswith(base + " "))
            if own and later > index and not re.match(r"[)\]}{]|else\b", text.strip()):
                break  # the next statement
            if is_let and re.search(r"\belse \{ return;? \};$", text):
                stop = (later, later)
                break
            if own and text.endswith("else {" if is_let else "{"):
                close = next((n for n in range(later + 1, len(lines)) if lines[n].startswith(base + "}")), None)
                stop = (later, close) if close else None
                break
            if is_let and own and text.endswith(";"):
                break
        if stop is None:
            continue
        head = " ".join(part.strip() for part in lines[index:stop[0] + 1])
        block = [part for part in lines[stop[0] + 1:stop[1]] if part.strip()]
        if block and block[-1].strip() not in ("return;", "return"):
            continue
        if any(re.search(r"\b(?:debug_)?assert(?:_\w+)?!|\bpanic!", part) for part in block):
            continue
        reads = variables(head, constants)
        if reads and reads <= given:
            continue
        starts = [part.strip() for part in block[:-1] if part.startswith(base + "    ")
                  and not part.startswith((base + "     ", base + "    )"))]
        says = bool(starts) and starts[-1].startswith(("eprintln!", "println!"))
        if is_let or reads or says:
            what = f"without {', '.join(sorted(reads))}" if reads else f"at `{head[:90]}`"
            return f"returns early {what}"
    return None


def suspects(text: str, given: set[str]) -> dict[tuple[str, ...], str]:
    """Each test of one file the rules name, by inline module path, and why."""
    constants, all_functions = dict(CONST.findall(text)), functions(text)
    reads = {id(fn): {name for name in variables(fn.body, constants) if BANK_VARIABLE.search(name)}
             for fn in all_functions}
    helpers = {fn.name: reads[id(fn)] for fn in all_functions if not fn.is_test and reads[id(fn)]}
    grown = True
    while grown:  # a helper that calls a helper that reads one
        grown = False
        for fn in all_functions:
            if fn.is_test or fn.name in helpers:
                continue
            through = [names for name, names in helpers.items() if re.search(rf"(?<![\w.:]){name}\(", fn.body)]
            if through:
                helpers[fn.name], grown = set().union(*through), True
    found = {}
    for fn in all_functions:
        if not fn.is_test:
            continue
        names = set(reads[id(fn)]).union(
            *(read for name, read in helpers.items() if re.search(rf"(?<![\w.:]){name}\(", fn.body)))
        ignored = IGNORE.search(fn.attributes)
        why = (f"reads {', '.join(sorted(names))}" if names else
               f"is ignored: {ignored[1]}" if ignored and FOR_A_BANK.search(ignored[1] or "") else
               gives_up(fn, constants, given))
        if why:
            found[(*fn.module, fn.name)] = why
    return found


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


def scan(sources: list[Crate]) -> dict[str, str]:
    """Every suspect as "<crate> <test path>", and why."""
    given = handed_to_children([text for crate in sources for text in crate.files.values()])
    return {f"{crate.name} {'::'.join((*crate.module(path), *test))}": why
            for crate in sources for path, text in crate.files.items()
            for test, why in suspects(text, given).items()}


# Tests a harness script starts by name, with the script that does.
DRIVEN = {
    "storage::tests::db_open_once_for_state_compare": "schema_cases.py",
    "storage::tests::db_ensure_schema_once_for_state_compare": "test_schema_executor.py",
    "startup::tests::db_startup_inputs_dump": "startup_cases.py",
    "service::tests::db_clock_reseed_retry": "clock_retry_cases.py",
    "bank::startup_tests::db_seating_recovers_an_abandoned_writer_transaction": "startup_ci.py",
    "bank::startup_tests::db_hydration_preserves_rows_vectors_and_seating_stamps": "startup_ci.py",
}


def selected(name: str) -> bool:
    """Whether a harness runs this test (a ``scan`` name)."""
    import database_tests
    import startup_ci
    from board import boundary
    crate, test = name.split(" ", 1)
    if crate == "client":
        return test in database_tests.CLIENT_TESTS
    return (test in database_tests.DAEMON_TESTS or test in startup_ci.BANK_IDENTITY_CHECKS or test in DRIVEN
            or test.startswith(startup_ci.SHADOW_DB_FILTERS)
            or any(test == each.test if each.exact else test.startswith(each.test)
                   for each in boundary.SELECTIONS.values()))


def unselected(found: dict[str, str]) -> dict[str, str]:
    return {name: why for name, why in found.items() if name not in KNOWN and not selected(name)}
