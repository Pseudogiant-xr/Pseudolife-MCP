"""Tests for rust/ci/pr_hygiene.py: the changelog-fragment and noreply-author
checks the guards job runs on every ordinary pull request."""
from __future__ import annotations

from pathlib import Path

import pytest
import yaml

from rust.ci import pr_hygiene as hygiene

ROOT = Path(__file__).resolve().parents[2]


def commit(author: str = "Pseudogiant-xr@users.noreply.github.com",
           committer: str | None = None, message: str = "feat: a change", sha: str = "a" * 40) -> dict:
    return {"sha": sha, "commit": {
        "author": {"email": author},
        "committer": {"email": committer if committer is not None else author},
        "message": message,
    }}


# --- noreply authors ------------------------------------------------------

# Every form `git log --format='%ae %ce' origin/master` showed on
# 11 December 2026, plus the Actions bot, which can open pull requests.
HISTORY_FORMS = (
    "Pseudogiant-xr@users.noreply.github.com",
    "269658392+Pseudogiant-xr@users.noreply.github.com",
    "106948551+Pseudogiant-xr@users.noreply.github.com",
    "49699333+dependabot[bot]@users.noreply.github.com",
    "315721945+blonkodev@users.noreply.github.com",
    "5268409+blacksheep25@users.noreply.github.com",
    "codex@users.noreply.github.com",
    "41898282+github-actions[bot]@users.noreply.github.com",
)


@pytest.mark.parametrize("email", HISTORY_FORMS)
def test_every_noreply_form_in_history_passes(email):
    assert hygiene.author_problems([commit(author=email)]) == []


def test_github_web_flow_committer_passes():
    # A merge or edit made on github.com is committed by GitHub itself.
    assert hygiene.author_problems([commit(committer="noreply@github.com")]) == []


@pytest.mark.parametrize("email", (
    "dev@example.com",
    "Pseudogiant-xr@users.noreply.github.com.example.com",
    "dev@noreply.github.com",
    "dev@users-noreply.github.com",
    "dev@users.noreply.github.co",
    "a b@users.noreply.github.com",
    "",
))
def test_an_address_that_is_not_noreply_fails(email):
    problems = hygiene.author_problems([commit(author=email, committer="noreply@github.com")])
    assert len(problems) == 1
    assert "author" in problems[0] and "aaaaaaaaaaaa" in problems[0]


def test_a_real_committer_address_fails_too():
    problems = hygiene.author_problems([commit(committer="dev@example.com")])
    assert len(problems) == 1 and "committer" in problems[0]


def test_the_error_masks_the_address_and_names_the_fix():
    (problem,) = hygiene.author_problems([commit(author="someone@example.com", committer="noreply@github.com")])
    assert "someone@" not in problem and "s***@example.com" in problem
    assert "users.noreply.github.com" in problem and "--reset-author" in problem


# --- changelog fragment ---------------------------------------------------

def changes(*pairs: str) -> list[tuple[str, str]]:
    return [tuple(pair.split(" ", 1)) for pair in pairs]  # type: ignore[misc]


def test_a_behaviour_change_without_a_fragment_fails():
    (problem,) = hygiene.changelog_problems(changes("M rust/daemon/src/config.rs"), [commit()])
    assert "rust/daemon/src/config.rs" in problem
    assert "changelog.d/" in problem and "Changelog: none" in problem


@pytest.mark.parametrize("status", ("A", "M"))
def test_an_added_or_edited_fragment_satisfies_it(status):
    assert hygiene.changelog_problems(
        changes("M rust/daemon/src/config.rs", f"{status} changelog.d/2026-12-11-a-change.md"), [commit()]) == []


def test_a_deleted_fragment_or_the_readme_does_not():
    assert hygiene.changelog_problems(
        changes("M ops/install.sh", "D changelog.d/2026-12-01-old.md"), [commit()])
    assert hygiene.changelog_problems(
        changes("M ops/install.sh", "M changelog.d/README.md"), [commit()])


@pytest.mark.parametrize("path", (
    "docs/dev/ci-budget.md", "README.md", "llms.txt", "CHANGELOG.md",
    "tests/test_changelog_fragments.py", "tests/conftest.py", "tests/suite_classes.txt",
    "rust/ci/test_docs_scope.py", "rust/shim/tests/cli_wait_mail_contract.rs",
    "rust/shim/src/cli/update/tests.rs", "rust/daemon/src/store/fact_tests.rs",
    "rust/daemon/harness/board/conductor_wake_live.py", "rust/cli_harness/rows/store.json",
    "rust/harness_support/database.py", "rust/extractor_harness/run.py",
    "rust/daemon/fixtures/seed.json",
))
def test_docs_test_code_and_test_data_need_no_fragment(path):
    assert hygiene.changelog_problems(changes(f"M {path}"), [commit()]) == []


@pytest.mark.parametrize("path", (
    # Packaging and shipped Markdown are never docs-only; CI tooling, product
    # code and anything merely named like a test are not test code.
    "plugin/README.md", "pyproject.toml", ".github/workflows/ci.yml", "rust/ci/pr_hygiene.py",
    "rust/shim/src/lib.rs", "rust/shim/src/testsupport.rs", "rust/Cargo.lock",
    "ops/ci_tests.sh", "evals/run_ladder.py", "rust/daemon/src/harness.rs",
))
def test_near_misses_of_the_exemptions_still_need_one(path):
    assert hygiene.changelog_problems(changes(f"M {path}"), [commit()])


def test_a_release_cut_needs_none_but_a_direct_changelog_edit_does():
    cut = changes("M CHANGELOG.md", "D changelog.d/2026-12-01-old.md", "M pyproject.toml")
    assert hygiene.changelog_problems(cut, [commit()]) == []
    assert hygiene.changelog_problems(changes("M CHANGELOG.md", "M pyproject.toml"), [commit()])


@pytest.mark.parametrize("line", (
    "Changelog: none - CI-only change",
    "Changelog: none — a refactor with no behaviour change",
    "changelog: None: test helper only",
))
def test_a_stated_reason_for_none_satisfies_it(line):
    message = f"ci: tidy\n\nBody text.\n\n{line}\nCo-Authored-By: Someone <noreply@anthropic.com>\n"
    assert hygiene.changelog_problems(
        changes("M .github/workflows/ci.yml"), [commit(), commit(message=message)]) == []


@pytest.mark.parametrize("line", ("Changelog: none", "Changelog: none -  ", "Changelog: none of these apply"))
def test_none_without_a_reason_is_refused_and_says_so(line):
    (problem,) = hygiene.changelog_problems(
        changes("M .github/workflows/ci.yml"), [commit(message=f"ci: tidy\n\n{line}\n")])
    assert "reason" in problem and "Changelog: none — <reason>" in problem


def test_the_signal_must_start_a_line():
    message = "ci: tidy\n\nThe old note said Changelog: none - but that was prose.\n"
    assert hygiene.changelog_problems(changes("M .github/workflows/ci.yml"), [commit(message=message)])


def test_an_empty_diff_needs_nothing():
    assert hygiene.changelog_problems([], [commit()]) == []


# --- the pull request as a whole -------------------------------------------

def test_integration_batches_and_non_pull_requests_are_not_checked():
    assert hygiene.skip_reason({"pull_request": {"head": {"ref": "integrate/2026-12-11-batch-1"}}})
    assert hygiene.skip_reason({}) is not None
    assert hygiene.skip_reason({"pull_request": {"head": {"ref": "ci/a-change"}}}) is None


def test_commits_are_read_page_by_page_until_the_total():
    pages = {1: [commit(sha=f"{i:040x}") for i in range(100)], 2: [commit(sha=f"{i:040x}") for i in range(100, 130)]}
    calls = []

    def get(path):
        calls.append(path)
        page = int(path.rsplit("page=", 1)[1])
        return {"total_commits": 130, "commits": pages.get(page, [])}

    assert len(hygiene.pull_request_commits(get, "o/r", "b" * 40, "c" * 40)) == 130
    assert calls[0].startswith(f"/repos/o/r/compare/{'b' * 40}...{'c' * 40}?per_page=100")


def test_a_short_commit_listing_fails_closed():
    def get(path):
        return {"total_commits": 5, "commits": [commit()] if path.endswith("page=1") else []}

    with pytest.raises(hygiene.ApiError, match="5"):
        hygiene.pull_request_commits(get, "o/r", "b" * 40, "c" * 40)


# --- where CI runs it --------------------------------------------------------

def guards_step() -> tuple[dict, dict]:
    workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))
    job = workflow["jobs"]["guards"]
    steps = [step for step in job["steps"] if "rust.ci.pr_hygiene" in str(step.get("run", ""))]
    assert len(steps) == 1, "guards runs the pull request checks exactly once"
    return job, steps[0]


def test_guards_runs_it_on_every_ordinary_pull_request():
    job, step = guards_step()
    condition = step["if"]
    assert "github.event_name == 'pull_request'" in condition
    assert "!startsWith(github.head_ref, 'integrate/')" in condition
    # Docs-only pull requests are checked too: the author check applies to
    # every commit, so the step does not read the docs decision.
    assert "outputs.docs" not in condition
    checkout = next(s for s in job["steps"] if str(s.get("uses", "")).startswith("actions/checkout"))
    assert checkout["with"]["fetch-depth"] == 2, "the merge commit's base parent gives the net diff"
    assert step["env"]["GITHUB_TOKEN"] == "${{ github.token }}"
