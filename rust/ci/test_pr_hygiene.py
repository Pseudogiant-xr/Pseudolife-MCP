"""Tests for rust/ci/pr_hygiene.py: the changelog-fragment and noreply-author
checks the guards job runs on every ordinary pull request."""
from __future__ import annotations

import ast
import json
from pathlib import Path
import subprocess
import sys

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
    # Domains are case-insensitive; a client may write them either way.
    "Someone@Users.Noreply.GitHub.com",
    "a" * 39 + "@users.noreply.github.com",
)


@pytest.mark.parametrize("email", HISTORY_FORMS)
def test_every_noreply_form_passes(email):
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
    "a" * 40 + "@users.noreply.github.com",
    "",
))
def test_an_address_that_is_not_noreply_fails(email):
    problems = hygiene.author_problems([commit(author=email, committer="noreply@github.com")])
    assert len(problems) == 1
    assert "author address" in problems[0] and "aaaaaaaaaaaa" in problems[0]
    assert "--reset-author" in problems[0]


def test_a_real_committer_address_fails_and_keeps_the_author():
    (problem,) = hygiene.author_problems([commit(committer="dev@example.com")])
    assert "committer address" in problem and "author address" not in problem
    # Rebasing rewrites the committer alone; --reset-author would also
    # overwrite a correct author.
    assert "git rebase -r -f <base>" in problem and "--reset-author" not in problem


def test_both_addresses_wrong_is_one_problem_naming_both():
    (problem,) = hygiene.author_problems([commit(author="dev@example.com")])
    assert "author address d***@example.com and committer address d***@example.com are" in problem


def test_the_error_masks_the_address_and_names_the_fix():
    (problem,) = hygiene.author_problems([commit(author="someone@example.com", committer="noreply@github.com")])
    assert "someone@" not in problem and "s***@example.com" in problem
    assert "users.noreply.github.com" in problem and "git rebase -r --exec" in problem


def test_the_fix_pushes_with_force_with_lease():
    # The shell guard blocks a plain --force, so the error names the push
    # that works.
    for problem in hygiene.author_problems([commit(author="dev@example.com"),
                                            commit(committer="dev@example.com")]):
        assert "push with `--force-with-lease`" in problem and "force-push" not in problem


def test_the_documented_signal_uses_a_plain_hyphen():
    assert hygiene.SIGNAL == "Changelog: none - <reason>"


@pytest.mark.skipif(sys.platform == "win32", reason=(
    "The step that prints this command runs only on ubuntu-latest, and on Windows `bash` "
    "by name is the WSL launcher (no distribution on hosted windows-latest), not Git's bash"))
def test_the_author_rewrite_leaves_noreply_authors_alone(tmp_path):
    # Run the suggested command's --exec body on two commits: a co-author's
    # noreply authorship stays, only the private address is replaced.
    (problem,) = hygiene.author_problems([commit(author="dev@example.com", committer="noreply@github.com")])
    body = problem.split("--exec '", 1)[1].split("' <base>", 1)[0]
    repo = tmp_path / "r"
    repo.mkdir()
    run(repo, "init", "-q", "-b", "master")
    run(repo, "config", "user.name", "fixer")
    run(repo, "config", "user.email", "1+fixer@users.noreply.github.com")
    for i, author in enumerate(("Co <2+co@users.noreply.github.com>", "Dev <dev@example.com>")):
        (repo / f"f{i}").write_text(str(i))
        run(repo, "add", ".")
        run(repo, "commit", "-q", "-m", "c", f"--author={author}")
    expected = {"master~1": "2+co@users.noreply.github.com", "master": "1+fixer@users.noreply.github.com"}
    for rev, author in expected.items():
        run(repo, "-c", "advice.detachedHead=false", "checkout", "-q", rev)
        subprocess.run(["bash", "-c", body], cwd=repo, check=True)
        assert run(repo, "log", "-1", "--format=%ae") == author


# --- changelog fragment ---------------------------------------------------

def changes(*pairs: str) -> list[tuple[str, str]]:
    return [tuple(pair.split(" ", 1)) for pair in pairs]  # type: ignore[misc]


def test_a_behaviour_change_without_a_fragment_fails():
    (problem,) = hygiene.changelog_problems(changes("M rust/daemon/src/config.rs"), [commit()])
    assert "rust/daemon/src/config.rs" in problem
    assert "changelog.d/" in problem and "Changelog: none - <reason>" in problem


def test_a_long_list_of_paths_is_cut_short():
    paths = [f"M rust/daemon/src/m{i}.rs" for i in range(12)]
    (problem,) = hygiene.changelog_problems(changes(*paths), [commit()])
    assert "m7.rs" in problem and "m8.rs" not in problem and "and 4 more" in problem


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
    # The docs lane's classifier: #2010 changed only evals/README.md.
    "evals/README.md", "rust/daemon/README.md", "rust/daemon/spec.md",
    "tests/test_changelog_fragments.py", "tests/conftest.py", "tests/suite_classes.txt",
    "rust/ci/test_docs_scope.py", "rust/conftest.py", "evals/tests/test_ladder.py",
    "rust/shim/tests/cli_wait_mail_contract.rs", "rust/shim/src/cli/update/tests.rs",
    "rust/daemon/src/store/fact_tests.rs", "rust/shim/src/cli/board_audit/testdata/stats.json",
    "rust/daemon/harness/board/conductor_wake_live.py", "rust/cli_harness/rows/store.json",
    "rust/harness_support/database.py", "rust/extractor_harness/run.py",
    "rust/daemon/fixtures/seed.json",
))
def test_docs_test_code_and_test_data_need_no_fragment(path):
    assert hygiene.changelog_problems(changes(f"M {path}"), [commit()]) == []


@pytest.mark.parametrize("path", (
    # Packaging and shipped Markdown are never docs-only; the installer
    # copies examples/claude.memory.md into users' AGENTS.md; CI tooling,
    # product code and anything merely named like a test are not test code.
    "plugin/README.md", "examples/claude.memory.md", "pyproject.toml", ".github/workflows/ci.yml",
    "rust/ci/pr_hygiene.py", "rust/shim/src/lib.rs", "rust/shim/src/testsupport.rs", "rust/Cargo.lock",
    "ops/ci_tests.sh", "evals/run_ladder.py", "rust/daemon/src/harness.rs",
    "plugin/hooks/test_hook.py", "ops/conftest.py", "ops/acceptance/README.md",
    "plugin/skills/dream/SKILL.md", "evals/prompts/extract.md",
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
    "Changelog: none (CI-only change)",
    "Changelog: none; CI only",
    "Changelog: none, CI only",
    "Changelog: none. CI only",
    "Changelog:none-ci",
))
def test_a_stated_reason_for_none_satisfies_it(line):
    message = f"ci: tidy\r\n\r\nBody text.\r\n\r\n{line}\r\nCo-Authored-By: Someone <noreply@anthropic.com>\r\n"
    assert hygiene.changelog_problems(
        changes("M .github/workflows/ci.yml"), [commit(), commit(message=message)]) == []


@pytest.mark.parametrize("line", ("Changelog: none", "Changelog: none -  ", "Changelog: none of these apply"))
def test_none_without_a_reason_is_refused_and_says_so(line):
    (problem,) = hygiene.changelog_problems(
        changes("M .github/workflows/ci.yml"), [commit(message=f"ci: tidy\n\n{line}\n")])
    assert "no reason after a dash or colon" in problem and "Changelog: none - <reason>" in problem


def test_the_signal_must_start_a_line():
    message = "ci: tidy\n\nThe old note said Changelog: none - but that was prose.\n"
    assert hygiene.changelog_problems(changes("M .github/workflows/ci.yml"), [commit(message=message)])


def test_an_empty_diff_needs_nothing():
    assert hygiene.changelog_problems([], [commit()]) == []


# --- the pull request as a whole -------------------------------------------

def pr_event(ref: str = "ci/a-change", head_repo: str = "o/r", user_type: str = "User") -> dict:
    return {"pull_request": {"head": {"ref": ref, "repo": {"full_name": head_repo}},
                             "base": {"repo": {"full_name": "o/r"}}, "user": {"type": user_type}}}


def test_only_this_repositorys_integration_batches_are_skipped():
    assert hygiene.skip_reason(pr_event("integrate/2026-12-11-batch-1"))
    assert hygiene.skip_reason({}) is not None
    assert hygiene.skip_reason(pr_event()) is None
    # A fork cannot skip both checks by naming its branch integrate/...
    assert hygiene.skip_reason(pr_event("integrate/x", head_repo="someone/r")) is None
    assert hygiene.skip_reason(pr_event("Integrate/x")) is None


def compare(pages: dict[int, list], total: int):
    calls = []

    def get(path):
        calls.append(path)
        return {"total_commits": total, "commits": pages.get(int(path.rsplit("page=", 1)[1]), [])}

    return get, calls


def test_commits_are_read_page_by_page_until_the_total():
    get, calls = compare({1: [commit(sha=f"{i:040x}") for i in range(100)],
                          2: [commit(sha=f"{i:040x}") for i in range(100, 130)]}, 130)
    assert len(hygiene.pull_request_commits(get, "o/r", "b" * 40, "c" * 40)) == 130
    assert calls[0].startswith(f"/repos/o/r/compare/{'b' * 40}...{'c' * 40}?per_page=100")
    assert len(calls) == 2


def test_a_short_or_repeating_listing_fails_closed():
    get, _ = compare({1: [commit()]}, 5)
    with pytest.raises(hygiene.ApiError, match="5"):
        hygiene.pull_request_commits(get, "o/r", "b" * 40, "c" * 40)
    # Overlapping pages that reach the total by repetition still fail.
    same = [commit(sha=f"{i:040x}") for i in range(100)]
    get, _ = compare({1: same, 2: same[:30]}, 130)
    with pytest.raises(hygiene.ApiError, match="100 distinct of 130"):
        hygiene.pull_request_commits(get, "o/r", "b" * 40, "c" * 40)


def _without(item: dict, path: tuple[str, ...], value=...) -> dict:
    import copy
    item = copy.deepcopy(item)
    *parents, last = path
    target = item
    for key in parents:
        target = target[key]
    if value is ...:
        del target[last]
    else:
        target[last] = value
    return item


@pytest.mark.parametrize("path, value, named", [
    (("sha",), ..., "`sha`"),
    (("commit", "author", "email"), ..., "`commit.author.email`"),
    (("commit", "committer", "email"), ..., "`commit.committer.email`"),
    (("commit", "message"), ..., "`commit.message`"),
    (("commit", "author", "email"), None, "`commit.author.email`"),
    (("commit", "message"), 7, "`commit.message`"),
    (("commit", "committer"), "text", "`commit.committer.email`"),
], ids=["no-sha", "no-author-email", "no-committer-email", "no-message", "null-email",
        "message-not-text", "committer-not-an-object"])
def test_a_commit_missing_a_field_the_checks_read_is_unreadable_not_a_failure(path, value, named):
    # T3: an absent address or message read as "" would leave the pull request
    # out for a false cause ("not a GitHub noreply address", "adds no
    # fragment"); it is an unreadable listing, for the guards step and build.
    get, _ = compare({1: [_without(commit(), path, value)]}, 1)
    with pytest.raises(hygiene.ApiError, match=named.replace(".", r"\.")):
        hygiene.pull_request_commits(get, "o/r", "b" * 40, "c" * 40)


def test_an_empty_address_or_message_is_read_not_refused():
    # The near miss: present but empty is a value the checks judge.
    get, _ = compare({1: [commit(author="", message="")]}, 1)
    (item,) = hygiene.pull_request_commits(get, "o/r", "b" * 40, "c" * 40)
    assert hygiene.author_problems([item])


def test_main_refuses_a_commit_missing_a_field(monkeypatch, tmp_path, capsys):
    monkeypatch.setattr(hygiene, "git", lambda *args, cwd: {"HEAD^1": "b" * 40, "HEAD^2": "c" * 40}[args[1]])
    monkeypatch.setattr(hygiene, "net_changes", lambda cwd: [("A", "ops/tool.py")])
    get, _ = compare({1: [_without(commit(), ("commit", "message"))]}, 1)
    assert hygiene.main(main_env(tmp_path, pr_event()), get=get, cwd=tmp_path) == 1
    err = capsys.readouterr().err
    assert "has no readable `commit.message`" in err and "a commit missing a field" in err


# --- main() on a real merge checkout ----------------------------------------

def run(repo: Path, *args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()


@pytest.fixture
def merge_checkout(tmp_path):
    """A repository whose HEAD is a pull request merge commit, as
    actions/checkout leaves it: HEAD^1 the base tip, HEAD^2 the head."""
    repo = tmp_path / "repo"
    repo.mkdir()
    run(repo, "init", "-q", "-b", "master")
    run(repo, "config", "user.email", "ci@users.noreply.github.com")
    run(repo, "config", "user.name", "ci")
    (repo / "README.md").write_text("base\n")
    run(repo, "add", ".")
    run(repo, "commit", "-q", "-m", "base")
    run(repo, "switch", "-q", "-c", "topic")
    (repo / "ops").mkdir()
    (repo / "ops" / "tool.py").write_text("print(1)\n")
    run(repo, "add", ".")
    run(repo, "commit", "-q", "-m", "feat: a tool")
    run(repo, "switch", "-q", "master")
    run(repo, "merge", "-q", "--no-ff", "-m", "merge", "topic")
    return repo


def main_env(tmp_path: Path, event: dict) -> dict:
    path = tmp_path / "event.json"
    path.write_text(json.dumps(event))
    return {"GITHUB_EVENT_PATH": str(path), "GITHUB_TOKEN": "t", "GITHUB_REPOSITORY": "o/r"}


def test_main_fails_a_pull_request_with_no_fragment_and_passes_a_bot(merge_checkout, tmp_path, capsys):
    head = run(merge_checkout, "rev-parse", "HEAD^2")
    get, calls = compare({1: [commit(sha=head)]}, 1)
    assert hygiene.main(main_env(tmp_path, pr_event()), get=get, cwd=merge_checkout) == 1
    assert "ops/tool.py" in capsys.readouterr().err
    assert calls[0].endswith(f"...{head}?per_page=100&page=1")
    get, _ = compare({1: [commit(sha=head)]}, 1)
    assert hygiene.main(main_env(tmp_path, pr_event(user_type="Bot")), get=get, cwd=merge_checkout) == 0
    assert "a bot opened this pull request" in capsys.readouterr().out


def test_main_still_checks_a_bots_addresses(merge_checkout, tmp_path, capsys):
    get, _ = compare({1: [commit(author="dev@example.com")]}, 1)
    assert hygiene.main(main_env(tmp_path, pr_event(user_type="Bot")), get=get, cwd=merge_checkout) == 1
    assert "not a GitHub noreply address" in capsys.readouterr().err


def test_main_fails_a_real_address_on_a_branch_of_this_repository(merge_checkout, tmp_path, capsys):
    message = "feat: a tool\n\nChangelog: none - a test\n"
    get, _ = compare({1: [commit(author="dev@example.com", message=message)]}, 1)
    assert hygiene.main(main_env(tmp_path, pr_event()), get=get, cwd=merge_checkout) == 1
    captured = capsys.readouterr()
    assert "not a GitHub noreply address" in captured.err and "::warning" not in captured.out


@pytest.mark.parametrize("head_repo", ("someone/r", None))
def test_main_only_warns_on_a_real_address_in_a_fork(merge_checkout, tmp_path, capsys, head_repo):
    # A fork's contributor may commit under their own address
    # (CONTRIBUTING.md); a deleted fork leaves the head repository null.
    message = "feat: a tool\n\nChangelog: none - a test\n"
    get, _ = compare({1: [commit(author="dev@example.com", message=message)]}, 1)
    event = pr_event(head_repo=head_repo)
    if head_repo is None:
        event["pull_request"]["head"]["repo"] = None
    assert hygiene.main(main_env(tmp_path, event), get=get, cwd=merge_checkout) == 0
    captured = capsys.readouterr()
    (line,) = [line for line in captured.out.splitlines() if line.startswith("::warning::")]
    # Workflow-command escaping: the rewrite's %ae survives as text.
    text = line.removeprefix("::warning::").replace("%0A", "\n").replace("%0D", "\r").replace("%25", "%")
    assert text.startswith("Warning, not a failure, because this pull request comes from a fork: Commit ")
    assert "not a GitHub noreply address" in text and "%ae" in text and "%ae" not in line
    assert "not a GitHub noreply address" not in captured.err


def test_main_fails_a_fork_on_its_changelog_and_still_only_warns_on_addresses(merge_checkout, tmp_path, capsys):
    get, _ = compare({1: [commit(author="dev@example.com")]}, 1)
    assert hygiene.main(main_env(tmp_path, pr_event(head_repo="someone/r")), get=get, cwd=merge_checkout) == 1
    captured = capsys.readouterr()
    assert "::warning::" in captured.out and "ops/tool.py" in captured.err
    assert "not a GitHub noreply address" not in captured.err


def test_main_annotates_at_most_ten_warnings_and_logs_every_one(merge_checkout, tmp_path, capsys):
    # GitHub shows at most ten warning annotations per step; the rest would
    # vanish from the run summary without a word.
    message = "feat: a tool\n\nChangelog: none - a test\n"
    listed = [commit(author="dev@example.com", message=message, sha=f"{i:040x}") for i in range(12)]
    get, _ = compare({1: listed}, 12)
    assert hygiene.main(main_env(tmp_path, pr_event(head_repo="someone/r")), get=get, cwd=merge_checkout) == 0
    out = capsys.readouterr().out.splitlines()
    annotated = [line for line in out if line.startswith("::warning::")]
    assert len(annotated) == 10 and "3 more commits" in annotated[-1]
    assert sum("comes from a fork: Commit " in line for line in out) == 12


def test_main_still_checks_a_forks_changelog_whatever_its_branch_is_called(merge_checkout, tmp_path, capsys):
    get, _ = compare({1: [commit()]}, 1)
    event = pr_event("integrate/2026-12-11-batch-1", head_repo="someone/r")
    assert hygiene.main(main_env(tmp_path, event), get=get, cwd=merge_checkout) == 1
    assert "ops/tool.py" in capsys.readouterr().err


def test_main_names_the_cause_when_it_cannot_read(merge_checkout, tmp_path, capsys):
    def broken(path):
        raise hygiene.ApiError("HTTP 404 for /repos/o/r/compare")

    assert hygiene.main(main_env(tmp_path, pr_event()), get=broken, cwd=merge_checkout) == 1
    assert "HTTP 404" in capsys.readouterr().err
    run(merge_checkout, "reset", "-q", "--hard", "HEAD^1")  # no longer a merge commit
    assert hygiene.main(main_env(tmp_path, pr_event()), get=broken, cwd=merge_checkout) == 1
    assert "fetch-depth: 2" in capsys.readouterr().err


def test_main_skips_a_batch_without_reading_anything(tmp_path, capsys):
    def unreachable(path):
        raise AssertionError("a batch reads nothing")

    event = pr_event("integrate/2026-12-11-batch-1")
    assert hygiene.main(main_env(tmp_path, event), get=unreachable, cwd=tmp_path) == 0
    assert "integration batch" in capsys.readouterr().out


# --- the one verdict the guards step and `ops/integrate.py build` act on ------
# These inject git's and GitHub's answers: no test here starts a process.

REASON = "feat: a tool\n\nChangelog: none - a test\n"


def test_evaluate_fails_addresses_and_a_missing_fragment():
    problems, warnings = hygiene.evaluate([("A", "ops/tool.py")], [commit(author="dev@example.com")],
                                          fork=False, bot=False)
    assert warnings == [] and len(problems) == 2
    assert problems[0].startswith("Commit aaaaaaaaaaaa: ") and "adds no changelog.d/ fragment" in problems[1]


def test_evaluate_only_warns_on_a_forks_addresses():
    problems, warnings = hygiene.evaluate([("A", "ops/tool.py")],
                                          [commit(author="dev@example.com", message=REASON)],
                                          fork=True, bot=False)
    assert problems == [] and len(warnings) == 1 and "not a GitHub noreply address" in warnings[0]


def test_evaluate_skips_a_bots_changelog_but_not_its_addresses():
    assert hygiene.evaluate([("M", "requirements.txt")], [commit()], fork=False, bot=True) == ([], [])
    problems, _ = hygiene.evaluate([("M", "requirements.txt")], [commit(committer="dev@example.com")],
                                   fork=False, bot=True)
    assert len(problems) == 1 and "committer address" in problems[0]


def test_address_summary_names_every_offending_commit_and_one_fix():
    listed = [commit(author="dev@example.com", sha="1" * 40), commit(sha="2" * 40),
              commit(committer="dev@example.com", sha="3" * 40)]
    line = hygiene.address_summary(listed)
    assert "\n" not in line and "111111111111 (author and committer)" in line and "333333333333 (committer)" in line
    assert "222222222222" not in line and "dev@" not in line
    assert "--reset-author" in line and "--force-with-lease" in line
    assert hygiene.address_summary([commit()]) is None
    only_committer = hygiene.address_summary([commit(committer="dev@example.com")])
    assert "git rebase -r -f <base>" in only_committer and "--reset-author" not in only_committer


def test_address_summary_and_author_problems_flag_the_same_commits():
    listed = [commit(author=email, sha=str(i) * 40) for i, email in enumerate(
        ("dev@example.com", "Pseudogiant-xr@users.noreply.github.com", "", "noreply@github.com"))]
    flagged = {problem.split(":", 1)[0].removeprefix("Commit ") for problem in hygiene.author_problems(listed)}
    assert flagged == {sha for sha, _ in hygiene.offenders(listed)} == {"0" * 12, "2" * 12}


@pytest.mark.parametrize("verdict, code", [(([], []), 0), ((["Changelog: from evaluate"], []), 1)])
def test_main_acts_on_evaluates_verdict(monkeypatch, tmp_path, capsys, verdict, code):
    # T4: the step's verdict is `evaluate`'s, the function `build` calls.
    monkeypatch.setattr(hygiene, "git", lambda *args, cwd: {"HEAD^1": "b" * 40, "HEAD^2": "c" * 40}[args[1]])
    monkeypatch.setattr(hygiene, "net_changes", lambda cwd: [("A", "ops/tool.py")])
    seen = []

    def evaluate(changes, commits, *, fork, bot):
        seen.append((changes, [c["sha"] for c in commits], fork, bot))
        return verdict

    monkeypatch.setattr(hygiene, "evaluate", evaluate)
    get, _ = compare({1: [commit()]}, 1)
    assert hygiene.main(main_env(tmp_path, pr_event()), get=get, cwd=tmp_path) == code
    assert seen == [([("A", "ops/tool.py")], ["a" * 40], False, False)]
    if code:
        assert "from evaluate" in capsys.readouterr().err


def test_the_batch_skip_names_build_as_the_check():
    reason = hygiene.skip_reason(pr_event("integrate/2026-12-11-batch-1"))
    assert "ops/integrate.py build" in reason and "own pull requests" not in reason


# --- where CI runs it --------------------------------------------------------

def test_guards_runs_it_last_on_every_pull_request():
    workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))
    job = workflow["jobs"]["guards"]
    steps = [step for step in job["steps"] if "rust.ci.pr_hygiene" in str(step.get("run", ""))]
    assert len(steps) == 1, "guards runs the pull request checks exactly once"
    (step,) = steps
    # Last and not skipped by an earlier red step, so every failure shows in
    # one run.
    assert job["steps"][-1] is step
    condition = step["if"]
    assert condition.startswith("${{ !cancelled() &&") and "github.event_name == 'pull_request'" in condition
    # The batch and fork decision is the script's (case-sensitive, own
    # repository only); docs-only pull requests are checked too.
    assert "head_ref" not in condition and "outputs.docs" not in condition
    checkout = next(s for s in job["steps"] if str(s.get("uses", "")).startswith("actions/checkout"))
    assert checkout["with"]["fetch-depth"] == 2, "the merge commit's base parent gives the net diff"
    assert step["env"]["GITHUB_TOKEN"] == "${{ github.token }}"


def test_it_imports_only_the_standard_library_and_this_repository():
    # The step needs no install, so a third-party import here (or in what it
    # imports) would break guards on every pull request.
    allowed = set(sys.stdlib_module_names) | {"ops", "rust", "__future__"}
    for rel in ("rust/ci/pr_hygiene.py", "rust/ci/parity_scope.py", "ops/ci_batch_passed.py"):
        tree = ast.parse((ROOT / rel).read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            names = ([alias.name for alias in node.names] if isinstance(node, ast.Import)
                     else [node.module or ""] if isinstance(node, ast.ImportFrom) and not node.level else [])
            for name in names:
                assert name.split(".")[0] in allowed, f"{rel} imports {name}"
