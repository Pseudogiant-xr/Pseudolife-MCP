"""Classify documentation changes for the hosted CI scope jobs."""
from __future__ import annotations

import argparse
import ast
from collections.abc import Iterable, Mapping
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys

from ops import ci_batch_passed
from ops.ci_batch_passed import BATCH_PREFIX, MASTER, ApiError, github_get
from rust.producer_census import EXTENSIONS as CENSUS_EXTENSIONS, fetch_frozen_sources

from .parity_scope import (RUST_PLAN_DOCS, is_docs, is_documentation_excluded, is_documentation_path,
                           plain_path)

ROOT = Path(__file__).resolve().parents[2]
CENSUS = "rust/producer-census.json"
SHA = re.compile(r"[0-9a-f]{40}")
# What ci.yml's "Classify the change" step calls Rust-only, in its own words
# (test_docs_scope.py keeps the two equal).
RUST_ONLY = re.compile(r"(rust/|\.github/workflows/rust\.yml$|CHANGELOG\.md$|changelog\.d/)")
# What a batch of Rust and documentation may change under rust/ besides
# documents: the crates and their harnesses, rust/ci's tests and data, the
# parity register's tool, and the workspace's manifest and lock. Anything else there runs everything, whether
# this file knows it or not: the pip pins and modules of rust/ci (this
# classifier included, since hosted CI runs the batch head's copy of it),
# rust/harness_support, the top level's Python, the toolchain pin and any new
# directory. The Python suite's lanes and fixtures rest on such files, and a
# list of the ones they use missed some twice (reviews of 22 and 23 December
# 2026). A Rust-only batch's verdict is ci.yml's and does not read this.
RUST_TREES = re.compile(
    r"rust/(?:(?:cli_harness|daemon|dossiers|evidence|extractor_harness|parity|shared|shim)/.+"
    r"|ci/test_\w+\.py|ci/(?:.+/)?[^/]+\.json|producer-census\.json|split_parity\.py|Cargo\.(?:toml|lock)|\.gitattributes|\.gitignore)")
# The files in those trees that the suite itself loads: modules and sources
# its shared helpers read, the schema its test databases are built from, and
# the two rust/ci test files its Windows lane runs. test_docs_scope.py derives
# them. They run everything too.
SUITE_LOADS = re.compile(
    r"rust/(?:cli_harness/(?:__init__|_credential_checks|credential_files)\.py"
    r"|daemon/src/storage/schema(?:\.sql|_plan\.json)"
    r"|shim/src/(?:cli/installer/mod|runtime/install)\.rs|ci/test_pr_precheck(?:_run)?\.py)")
# The guards steps such a batch runs in place of the Python suite lanes. Its
# master push skips the lanes only if the batch passed every one.
GUARDS_STEPS = ("Tree-wide guards", "Documentation guards and readers", "Live tests that read rust/ files")
CI_WORKFLOW = ".github/workflows/ci.yml"
DOC_GUARDS = (
    "tests/test_release_ux.py", "tests/test_llms_txt.py", "tests/test_atlas_currency.py",
    "tests/test_eval_evidence.py", "tests/test_i18n_readme.py", "tests/test_claude_md_citations.py",
    "tests/test_extractor_model_lists.py",
)
DIVERGENCE_POINTER_READER = (
    "rust/ci/test_divergences_ledger.py::test_the_committed_ledger_is_the_pointer_and_a_valid_directory"
)
RERANK_READER = ("rust/daemon/harness/test_w2d_rerank_check.py"
                 "::test_the_declared_case_is_the_truncated_lorem_pool_and_its_entry_exists")
# Some readers resolve directories or snapshots instead of naming the file.
DIRECTORY_READERS = {
    "changelog.d/": ("tests/test_changelog_fragments.py",),
    "docs/i18n/": ("tests/test_plugin_packaging.py",),
    "docs/guide/": ("tests/test_plugin_packaging.py",),
    "evals/subagent_tier_bench/results/": (
        "tests/test_subagent_tier_bench.py::test_the_committed_pilot_scores_and_is_scrubbed",
    ),
    "examples/": ("tests/test_plugin_packaging.py",),
    "rust/daemon/divergences/": (
        DIVERGENCE_POINTER_READER,
        "rust/ci/test_divergences_ledger.py::test_the_committed_directory_renders_and_parses_back_to_itself",
        "rust/ci/test_divergences_ledger.py::test_the_committed_index_carries_no_count_table",
        "rust/ci/test_divergences_ledger.py::test_counts_of_the_committed_ledger_cover_every_entry",
        RERANK_READER,
    ),
}
CENSUS_READERS = (
    "rust/test_producer_census.py::test_current_tree_census_has_real_producer_floors",
    "rust/test_producer_census.py::test_snapshot_is_independent_of_source_commit_history",
)
PLAN_READER = "rust/ci/test_parity_scope.py::test_the_plan_pages_counted_as_docs_are_read_by_no_code"
CONTRACT_READER = "rust/test_contract_inventory.py"
PARITY_READERS = (
    "rust/ci/test_parity_ledger.py::test_the_committed_register_is_the_pointer_and_a_valid_directory",
    "rust/ci/test_parity_ledger.py::test_the_committed_directory_renders_and_parses_back_to_itself",
    "rust/ci/test_parity_ledger.py::test_the_rendered_register_is_what_readers_get",
    CONTRACT_READER,
)
READER_FILE = re.compile(r"tests/(?:[a-zA-Z0-9_-]+/)*test_[a-zA-Z0-9_]+\.py")
TEST_TARGET = re.compile(
    rf"(?:{READER_FILE.pattern}|rust/(?:ci/)?test_[A-Za-z0-9_]+\.py)(?:::test_[A-Za-z0-9_]+)?"
    rf"|{re.escape(RERANK_READER)}"
)


def reader_targets(file: str, names: list[str]) -> set[str]:
    """Use individual tests for direct literals, or the file for shared readers."""
    source = ast.parse((ROOT / file).read_bytes(), filename=file)
    nodes = list(ast.walk(source))
    docstrings = {id(body[0].value) for node in nodes
                  if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef))
                  and (body := node.body) and isinstance(body[0], ast.Expr)
                  and isinstance(body[0].value, ast.Constant) and isinstance(body[0].value.value, str)}
    # A path overwritten by a fixture does not read the checkout document.
    writes = {id(part) for node in nodes if isinstance(node, ast.Call)
              and isinstance(node.func, ast.Attribute) and node.func.attr in ("write_text", "write_bytes")
              for part in ast.walk(node.func.value)}
    tests = [node for node in source.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
             and node.name.startswith("test_")]
    targets = set()
    for node in nodes:
        if (not isinstance(node, ast.Constant) or id(node) in docstrings or id(node) in writes
                or not isinstance(node.value, (str, bytes))):
            continue
        if not any(name in str(node.value).casefold() for name in names):
            continue
        owner = next((test for test in tests
                      if min(item.lineno for item in (test, *test.decorator_list)) <= node.lineno <= test.end_lineno), None)
        if owner is None or any(isinstance(ref, ast.Name) and ref.id == owner.name for ref in nodes):
            return {file}
        targets.add(f"{file}::{owner.name}")
    return targets


def documentation_only(paths: Iterable[str], *, allow_generated_census: bool = False) -> bool:
    """True for a nonempty docs diff, optionally with the batch's census."""
    docs = False
    for path in paths:
        if is_docs(path) and not is_documentation_excluded(path):
            docs = True
        elif not (allow_generated_census and path == CENSUS):
            return False
    return docs


def pull_request_docs(paths: list[str], regular: bool) -> bool:
    """The documentation shortcut's path rule for a pull request's net diff."""
    docs = [path for path in paths if path != CENSUS]
    return regular and bool(docs) and all(map(is_documentation_path, docs))


def pull_request_skips_rust(paths: list[str], regular: bool, *, docs_lane: bool = True) -> bool:
    """Whether scope skips the Rust lanes of a pull request whose merge
    changes `paths` against its base tip (`regular`: every mode is a regular
    file). `docs_lane` says the documentation lane's test selection is
    available; without it only the narrower `documentation_only` rule skips.
    `rust_scope` decides with this, and `ops/integrate.py build` runs the
    frozen base's copy, so admission never waits for a replay CI skipped."""
    if docs_lane and pull_request_docs(paths, regular):
        return True
    return bool(paths) and regular and documentation_only(paths, allow_generated_census=True)


def rust_reads(paths: Iterable[str]) -> list[str]:
    """The documents among ``paths`` that a Rust source reads from the
    checkout, as the dreaming guide's test does (issue #2186). A pull request
    that changes one runs the Rust job, whatever else is documentation.

    Read from the sources, so a new reader needs no entry here: a string
    literal in a .rs file under rust/ that ends in ``../<path>``, or in
    ``../<folder>`` for a folder above it, or that is exactly ``<path>`` (for
    a document in a folder; "README.md" alone names many a fixture's own
    file). Not seen: a path put together from smaller pieces, and a crate's
    own document named from inside the crate (``../README.md``)."""
    found = []
    for path in paths:
        folders = [str(parent) for parent in PurePosixPath(path).parents][:-1]
        literals = [f'../{path}"', *(f'../{folder}{end}' for folder in folders for end in ('"', '/"'))]
        if folders:
            literals.append(f'"{path}"')
        scan = subprocess.run(["git", "grep", "-q", "-F", "-f", "-", "--", ":(glob)rust/**/*.rs"],
                              cwd=ROOT, input=("\n".join(literals) + "\n").encode("utf-8"),
                              capture_output=True, timeout=45)
        if scan.returncode not in (0, 1):
            raise ValueError("could not search the Rust sources for the changed documents")
        if scan.returncode == 0:
            found.append(path)
    return found


def rust_docs_accepts(path: str) -> bool:
    """Whether a batch of Rust and documentation may change this path."""
    if not plain_path(path):
        return False
    if is_documentation_path(path):
        return True
    if path.startswith("rust/"):
        return bool(RUST_TREES.fullmatch(path)) and not SUITE_LOADS.fullmatch(path)
    return bool(RUST_ONLY.match(path))


def rust_docs_paths(paths: list[str], regular: bool) -> list[str]:
    """The documents (and any census) of a net diff that changes Rust and
    documentation and nothing else, or [] for every other diff.

    Each path must be one the documentation classifier accepts, or one ci.yml
    calls Rust-only that the Python suite itself does not rest on
    (`rust_docs_accepts`), with something under rust/. A diff either rule
    covers alone is left to that rule. `ops/integrate.py` asks master's copy which
    heads these are when it merges a batch built after a drop."""
    if not regular or not any(path.startswith("rust/") for path in paths) or not all(map(rust_docs_accepts, paths)):
        return []
    if all(map(RUST_ONLY.match, paths)) or pull_request_docs(paths, regular):
        return []
    return [path for path in paths if path == CENSUS or is_documentation_path(path)]


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=ROOT, timeout=45).decode("utf-8")


def changed_paths(base: str, head: str = "HEAD") -> tuple[list[str], bool]:
    # Keep both sides of renames and inspect both tree modes. A type change
    # or deletion can otherwise hide a symlink or gitlink behind a docs path.
    raw = git("diff", "--raw", "-z", "--no-renames", base, head, "--")
    if not raw:
        return [], True
    if not raw.endswith("\0"):
        raise ValueError("incomplete raw Git diff")
    records = iter(raw[:-1].split("\0"))
    paths = []
    regular = True
    for metadata, path in zip(records, records, strict=True):
        if not metadata.startswith(":") or not path:
            raise ValueError("malformed raw Git diff record")
        old_mode, new_mode, _, _, _ = metadata[1:].split()
        regular &= {old_mode, new_mode} <= {"000000", "100644", "100755"}
        paths.append(path)
    return paths, regular


def is_direct_push(env: Mapping[str, str], after: str) -> bool:
    """Confirm that the tip is not an integration batch merge."""
    if not env.get("GITHUB_TOKEN"):
        raise ValueError("no token for the push's associated pull requests")
    get = github_get(env["GITHUB_TOKEN"], env["GITHUB_API_URL"])
    pulls = get(f"/repos/{env['GITHUB_REPOSITORY']}/commits/{after}/pulls")
    # Ambiguous or unrecognised replies cannot authorize the shortcut.
    if not isinstance(pulls, list) or len(pulls) > 1:
        raise ValueError("ambiguous associated pull requests")
    if not pulls:
        headers = git("cat-file", "commit", after).partition("\n\n")[0]
        if sum(line.startswith("parent ") for line in headers.splitlines()) > 1:
            # An empty association on a merge may also be a batch whose
            # pull request is not visible through the API yet.
            raise ValueError("merge has no associated pull request")
        return True
    pull = pulls[0]
    if (not isinstance(pull, dict) or not isinstance(pull.get("head"), dict)
            or not isinstance(pull.get("base"), dict) or pull["base"].get("ref") != "master"
            or pull.get("merge_commit_sha") != after
            or not isinstance(pull.get("merged_at"), str) or not pull["merged_at"]):
        raise ValueError("unreadable associated pull request")
    ref = pull["head"].get("ref")
    if not isinstance(ref, str) or not ref:
        raise ValueError("missing associated pull request head ref")
    # Leave even a failed or mismatched batch merge to the existing batch
    # logic. It independently checks the tree and job results.
    return not ref.startswith(BATCH_PREFIX)


def push_changes(env: Mapping[str, str]) -> tuple[str, list[str], bool]:
    """The pushed commit, and what an unforced master push changed; raises
    when the range is not exactly the event's."""
    payload = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    if (env.get("GITHUB_EVENT_NAME") != "push" or env.get("GITHUB_REF") != MASTER
            or payload.get("ref") != MASTER or payload.get("forced") is not False):
        raise ValueError("not an unforced master update")
    before, after = payload.get("before"), payload.get("after")
    if (not all(isinstance(sha, str) and SHA.fullmatch(sha) and sha.strip("0")
                for sha in (before, after))
            or before == after or after != env.get("GITHUB_SHA") or after != git("rev-parse", "HEAD").strip()):
        raise ValueError("no exact before/after range at this checkout")
    try:
        git("cat-file", "-e", f"{before}^{{commit}}")
    except subprocess.CalledProcessError:
        # A multi-commit push can start beyond checkout's depth of two.
        # Fetch the event's exact tip, which may have moved again since.
        git("fetch", "--no-tags", "--depth=1", "origin", before)
    paths, regular = changed_paths(before, after)
    if not paths:
        raise ValueError("empty changed-file range")
    return after, paths, regular


def push_paths(env: Mapping[str, str]) -> tuple[str, list[str]]:
    """Read the exact regular documentation paths of a direct master push."""
    try:
        after, paths, regular = push_changes(env)
        if regular and all(map(is_documentation_path, paths)) and is_direct_push(env, after):
            return "docs", paths
        return "other", []
    except (ApiError, OSError, subprocess.SubprocessError, ValueError, KeyError, AttributeError) as error:
        print(f"Docs-only push scope unavailable: {error}", file=sys.stderr)
        return "unknown", []


def batch_passed_guards(env: Mapping[str, str]) -> bool:
    """Whether the batch this master push merges passed `guards` on the same
    tree with every one of GUARDS_STEPS run."""
    passed, reason = ci_batch_passed.decide(
        github_get(env["GITHUB_TOKEN"], env["GITHUB_API_URL"]), repo=env["GITHUB_REPOSITORY"],
        event="push", ref=env["GITHUB_REF"], sha=env["GITHUB_SHA"], workflow=CI_WORKFLOW,
        required_steps={"guards": GUARDS_STEPS})
    if "guards" not in passed:
        print(f"Rust and documentation push: the batch's guards do not stand in for the lanes ({reason})",
              file=sys.stderr)
        return False
    return True


def doc_tests(paths: list[str]) -> list[str]:
    """Select the standing guards and tracked tests naming touched basenames."""
    names = sorted({PurePosixPath(path).name.casefold() for path in paths})
    scan = subprocess.run(
        ["git", "grep", "-l", "-z", "-i", "-F", "-f", "-", "--", ":(glob)tests/**/test_*.py"],
        cwd=ROOT, input=("\n".join(names) + "\n").encode("utf-8"), capture_output=True, timeout=45)
    if scan.returncode not in (0, 1) or (
            scan.returncode == 0 and not scan.stdout.endswith(b"\0")
            or scan.returncode == 1 and scan.stdout):
        raise ValueError("could not enumerate tests naming the changed documents")
    files = set(scan.stdout.decode("utf-8").rstrip("\0").split("\0")) if scan.stdout else set()
    if not all(READER_FILE.fullmatch(test) for test in files):
        raise ValueError("unrecognized reader test path")
    readers = set(DOC_GUARDS)
    for prefix, tests in DIRECTORY_READERS.items():
        if any(path.startswith(prefix) for path in paths):
            readers.update(tests)
    if "rust/daemon/divergences.md" in paths:
        readers.add(DIVERGENCE_POINTER_READER)
    if CENSUS in paths or any(
            path.startswith(("docs/", "examples/")) and PurePosixPath(path).suffix in CENSUS_EXTENSIONS
            for path in paths):
        readers.update(CENSUS_READERS)
    if RUST_PLAN_DOCS.intersection(paths):
        readers.add(PLAN_READER)
    if "rust/PARITY.md" in paths or any(path.startswith("rust/parity/") for path in paths):
        readers.update(PARITY_READERS)
    for file in sorted(files - readers):
        readers.update(reader_targets(file, names))
    return sorted(readers)


def pull_request_changes(env: Mapping[str, str]) -> tuple[list[str], bool]:
    sha = env.get("GITHUB_SHA")
    if not env.get("HEAD_REF") or not sha or sha != git("rev-parse", "HEAD").strip():
        raise ValueError("pull request checkout identity is unavailable")
    return changed_paths("HEAD^1")


def docs_selection(env: Mapping[str, str]) -> tuple[str, list[str]]:
    """Only emit an affirmative shortcut with a complete test selection."""
    try:
        event = env.get("GITHUB_EVENT_NAME") or env.get("EVENT_NAME")
        if event == "push":
            decision, paths = push_paths(env)
            if decision != "docs":
                return decision, []
        elif event == "pull_request":
            paths, regular = pull_request_changes(env)
            if not pull_request_docs(paths, regular):
                return "other", []
        else:
            return "other", []
        return "docs", doc_tests(paths)
    except (OSError, subprocess.SubprocessError, ValueError, SyntaxError) as error:
        print(f"Docs-only selection unavailable: {error}", file=sys.stderr)
        return "unknown", []


def rust_docs_selection(env: Mapping[str, str]) -> tuple[bool, list[str]]:
    """Whether this run may skip the Python suite lanes for a change of only
    Rust and documentation, and the documents' tests that run instead.

    Only a batch pull request, or the master push of a batch that passed all
    three guards steps on the same tree (the next nightly then runs the
    lanes). Anything unproved or unreadable is (False, []): everything runs."""
    try:
        event = env.get("GITHUB_EVENT_NAME") or env.get("EVENT_NAME")
        if event == "pull_request" and env.get("HEAD_REF", "").startswith(BATCH_PREFIX):
            documents = rust_docs_paths(*pull_request_changes(env))
        elif event == "push":
            _, paths, regular = push_changes(env)
            documents = rust_docs_paths(paths, regular)
            if documents and not batch_passed_guards(env):
                return False, []
        else:
            return False, []
        return (True, doc_tests(documents)) if documents else (False, [])
    except (ApiError, OSError, subprocess.SubprocessError, ValueError, KeyError, AttributeError,
            SyntaxError) as error:
        print(f"Rust and documentation scope unavailable: {error}", file=sys.stderr)
        return False, []


def run_beside(tests: list[str]) -> list[str]:
    """The selected tests the guards job's other two test steps do not run
    whole. A Rust and documentation batch runs all three steps, and one large
    file they share (tests/test_integrate_script.py names most guides) would
    otherwise run twice and could pass the job's time bound: guards took up to
    18.0 of its 25 minutes on Rust-only batches (runs 48942246157 and
    48829866635, 12 December 2026)."""
    import yaml  # the test tooling guards installs; scope has none

    steps = yaml.safe_load((ROOT / CI_WORKFLOW).read_text(encoding="utf-8"))["jobs"]["guards"]["steps"]
    whole = set()
    for name in (GUARDS_STEPS[0], GUARDS_STEPS[2]):
        (step,) = [step for step in steps if step.get("name") == name]
        words = step["run"].split()
        if words[:3] != ["python", "-m", "pytest"] or {"-k", "-m", "--deselect", "--ignore"} & set(words[3:]):
            raise ValueError(f"cannot tell which files {name!r} runs whole")
        whole.update(word for word in words[3:] if READER_FILE.fullmatch(word))
    return [test for test in tests if test.split("::", 1)[0] not in whole]


def fetch_contract_pins() -> None:
    """Fetch the commits CONTRACT_READER reads old tests and sources from,
    into a shallow checkout that lacks them."""
    from rust.contract_inventory import ORACLE, PHASE1_ORACLE
    for pin in (ORACLE, PHASE1_ORACLE):
        if subprocess.run(["git", "cat-file", "-e", f"{pin}^{{commit}}"], cwd=ROOT, capture_output=True).returncode:
            subprocess.run(["git", "fetch", "--quiet", "--no-tags", "--depth=1", "origin", pin],
                           cwd=ROOT, check=True, timeout=120)


def report_census(env: Mapping[str, str]) -> None:
    # --ci-check reports drift for a push that changes only docs. Its
    # currency gate still applies to batch PRs and census/inventory changes.
    # The scope job's two-commit checkout lacks the census's pinned frozen
    # sources; fetch that one commit first.
    fetch_frozen_sources(ROOT)
    result = subprocess.check_output([sys.executable, str(ROOT / "rust/producer_census.py"), "--ci-check"],
                                     cwd=ROOT, env=env, timeout=60, encoding="utf-8")
    print(result, end="")
    with Path(env["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary:
        summary.write(f"### Producer census\n\n{result}\n")


def rust_scope(env: Mapping[str, str], *, docs: bool | None = None) -> tuple[bool, bool]:
    """Return whether to run full lanes and whether to run Rust lanes.

    A pull request of documents alone skips the Rust lanes unless a Rust
    source reads one of them (`rust_reads`). The master push of such a change
    still skips them: its pull request ran them, and the nightly does."""
    event = env.get("EVENT_NAME")
    try:
        if docs is None:
            docs = docs_selection(env)[0] == "docs"
        if docs:
            # For a pull request, pull_request_skips_rust with its docs lane.
            if event == "push":
                report_census(env)
                return True, False
            read = rust_reads(pull_request_changes(env)[0])
            if read:
                print(f"The Rust job runs: a Rust source reads {', '.join(read)}")
            return bool(env.get("HEAD_REF", "").startswith(BATCH_PREFIX)), bool(read)
        if event == "pull_request":
            base = "HEAD^1"
        elif event == "merge_group" and env.get("MERGE_GROUP_BASE_REF") == MASTER:
            # Master's current tip includes every unmerged queue entry in
            # the diff. The event's base_sha can name an entry ahead of us.
            git("fetch", "--no-tags", "--depth=1", "origin", MASTER)
            base = "FETCH_HEAD"
        else:
            return True, True
        paths, regular = changed_paths(base)
        if paths:
            head_ref = env.get("HEAD_REF")
            ordinary = event == "pull_request" and head_ref and not head_ref.startswith(BATCH_PREFIX)
            # Here the documentation lane was not selected: its rule or its
            # test selection failed, so only the narrower rule may skip.
            skips = (pull_request_skips_rust(paths, regular, docs_lane=False) if event == "pull_request"
                     else regular and documentation_only(paths, allow_generated_census=True))
            return not ordinary, not skips or bool(rust_reads(filter(is_documentation_path, paths)))
    except (OSError, subprocess.SubprocessError, ValueError, KeyError) as error:
        print(f"Rust scope unavailable: {error}", file=sys.stderr)
    return True, True


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workflow", choices=("ci", "rust", "tests"))
    args = parser.parse_args()
    if args.workflow == "tests":
        tests = json.loads(os.environ["DOC_TESTS"])
        if (not isinstance(tests, list) or not all(isinstance(path, str) and TEST_TARGET.fullmatch(path) for path in tests)
                or not set(DOC_GUARDS) <= set(tests)):
            parser.error("invalid docs test selection")
        if os.environ.get("RUST_DOCS") == "true":
            beside = run_beside(tests)
            print(f"docs: this job's other steps run {len(tests) - len(beside)} of the {len(tests)} selected "
                  f"targets: {', '.join(sorted(set(tests) - set(beside)))}", flush=True)
            tests = beside
        if any(test.startswith("rust/test_producer_census.py") for test in tests):
            # The guards job's one-commit checkout lacks the census's pinned
            # frozen sources; fetch that one commit for its readers.
            fetch_frozen_sources(ROOT)
        if CONTRACT_READER in tests:
            fetch_contract_pins()
        raise SystemExit(subprocess.call([sys.executable, "-m", "pytest", "-q", *tests], cwd=ROOT))
    decision, tests = docs_selection(os.environ)
    if args.workflow == "ci":
        rust_docs = False
        if decision == "other":
            rust_docs, tests = rust_docs_selection(os.environ)
        result = (f"decision={decision}\nrust_docs={str(rust_docs).lower()}\n"
                  f"docs_tests={json.dumps(tests)}\n")
    else:
        full, rust = rust_scope(os.environ, docs=decision == "docs")
        optimized = decision == "docs" and not rust
        result = f"full={str(full).lower()}\nrust={str(rust).lower()}\ndocs={str(optimized).lower()}\n"
    print(result, end="")
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
        output.write(result)


if __name__ == "__main__":
    main()
