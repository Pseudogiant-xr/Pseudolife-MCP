"""Pull request checks for ci.yml's guards job and `ops/integrate.py build`:
a changelog fragment, or a stated reason for none, and GitHub noreply commit
addresses.

Two written rules had no mechanical check: a behaviour change adds a
`changelog.d/` fragment (CLAUDE.md "Shipping checklist" item 1;
tests/test_changelog_fragments.py checks only a fragment's format), and
commits use a GitHub noreply address ("Repo hygiene").

- **Changelog.** The pull request's net diff (its merge commit against the
  base parent, as `scope` reads it) needs an added or edited
  `changelog.d/*.md` fragment unless:
  - every changed path is documentation (`is_docs` or
    `is_documentation_path`, the two docs rules CI uses, less the files
    the installer ships to users) or test code or test data (`TEST_PATH`);
  - it is a release cut, which folds the fragments into CHANGELOG.md;
  - a bot opened it (a Dependabot security update cannot add a fragment);
  - a commit message line says `Changelog: none - <reason>` (a dash,
    colon or other punctuation also separates), with a reason.
- **Noreply addresses.** Each commit the pull request adds (the compare of
  its base and head, so master commits merged forward are not counted)
  has an author and a committer address of the form
  `[<id>+]<login>@users.noreply.github.com` or GitHub's own
  `noreply@github.com`. CI sees a commit only after it is pushed, so this
  is a backstop that keeps such a commit off master, not prevention. On a
  fork pull request another address is a warning, not a failure, because
  CONTRIBUTING.md lets an outside contributor commit under their own.

Where it runs: wherever `guards` runs, which is where ci.yml's `scope`
skips the Python lanes. That is every ordinary pull request with a
readable, non-empty diff. A pull request whose head ref is `integrate/*`
(a fork's included) or that has no head ref is classified by its diff, so
the step runs there only when that diff is Rust-only or docs-only; an
unreadable or empty diff runs the full lanes and not this step. So a pull
request can reach a batch without this step having passed on its head.
`python ops/integrate.py build` therefore runs the same checks (`evaluate`,
with the commits of `pull_request_commits` and the changes of
`net_changes`) on every member before it merges it, against the member's
merge with the batch base, and leaves out a member that fails. When the
step runs on an integration batch (an `integrate/*` branch of this
repository) it skips both checks, because `build` checked each member. A
fork pull request is otherwise checked like any other, an `integrate/*`
branch on a fork included; the job's read-only token is enough. Standard
library only: the step runs whatever the job installed.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import sys
from collections.abc import Callable, Iterable, Mapping

from ops.ci_batch_passed import BATCH_PREFIX, ApiError, github_get

from .parity_scope import is_docs, is_documentation_excluded, is_documentation_path

ROOT = Path(__file__).resolve().parents[2]
PAGE = 100
NOREPLY = re.compile(
    r"(?:\d+\+)?[a-z0-9][a-z0-9-]{0,38}(?:\[bot\])?@users\.noreply\.github\.com", re.IGNORECASE)
GITHUB_ITSELF = "noreply@github.com"
FRAGMENT = re.compile(r"changelog\.d/(?!README\.md$)[^/]+\.md")
# Test code and test data: the written rule exempts test-only changes.
TEST_PATH = re.compile(
    r"tests/.+"
    r"|(?:rust|evals)/(?:.+/)?(?:test_[A-Za-z0-9_]*\.py|conftest\.py)"
    r"|rust/(?:.+/)?(?:tests|testdata|fixtures)/.+|rust/.+/tests\.rs|rust/.+_tests\.rs"
    r"|rust/(?:daemon/harness|cli_harness|harness_support|extractor_harness)/.+")
NONE_LINE = re.compile(r"(?im)^[ \t]*changelog:[ \t]*none\b(.*)$")
NONE_REASON = re.compile(r"[ \t]*[-—–:;,.(][ \t]*(\S.*)")
SIGNAL = "Changelog: none - <reason>"
SHOWN = 8
# GitHub shows at most ten warning annotations per step (Actions workflow
# commands documentation, December 2026); the last one says how many more.
ANNOTATED = 9
FORK_WARNING = "Warning, not a failure, because this pull request comes from a fork: "

Get = Callable[[str], object]


def mask(email: str) -> str:
    """The address with its local part hidden, so the log repeats no more of
    it than the domain."""
    local, at, domain = email.partition("@")
    if not at:
        return "(no address)" if not email else "(not an address)"
    return f"{local[:1]}***@{domain}"


def noreply(email: str) -> bool:
    return email.lower() == GITHUB_ITSELF or NOREPLY.fullmatch(email) is not None


def offenders(commits: Iterable[Mapping]) -> list[tuple[str, dict[str, str]]]:
    """(short sha, {role: address}) of each commit whose author or committer
    address is not a GitHub noreply address."""
    found = []
    for item in commits:
        bad = {}
        for role in ("author", "committer"):
            email = str(((item.get("commit") or {}).get(role) or {}).get("email") or "")
            if not noreply(email):
                bad[role] = email
        if bad:
            found.append((str(item.get("sha", ""))[:12], bad))
    return found


def rewrite_command(author: bool) -> str:
    if author:
        # Only commits whose author is not noreply: another contributor's
        # correct authorship stays.
        return ("git rebase -r --exec 'case \"$(git log -1 --format=%ae)\" in "
                "*@users.noreply.github.com) ;; *) git commit --amend --no-edit --reset-author ;; esac' <base>")
    # Rebasing rewrites only the committer, keeping a correct author.
    return "git rebase -r -f <base>"


SET_ADDRESS = ("set `git config user.email <id>+<login>@users.noreply.github.com` "
               "(GitHub's Settings > Emails shows yours)")


def author_problems(commits: Iterable[Mapping]) -> list[str]:
    problems = []
    for sha, bad in offenders(commits):
        what = " and ".join(f"{role} address {mask(email)}" for role, email in bad.items())
        problems.append(
            f"Commit {sha}: the {what} {'is' if len(bad) == 1 else 'are'} not a GitHub noreply address. "
            f"Fix: {SET_ADDRESS}, rewrite the pull request's commits with `{rewrite_command('author' in bad)}`, "
            "and push with `--force-with-lease`. The old commit stays readable through this pull request's refs, so a "
            "private address that was pushed is already public.")
    return problems


def address_summary(commits: Iterable[Mapping]) -> str | None:
    """`author_problems` in one line, for `ops/integrate.py build`: every
    offending commit and one fix, or None when there is none."""
    found = offenders(commits)
    if not found:
        return None
    named = [f"{sha} ({' and '.join(bad)})" for sha, bad in found]
    shown = ", ".join(named[:SHOWN]) + (f" and {len(named) - SHOWN} more" if len(named) > SHOWN else "")
    rewrite = rewrite_command(any("author" in bad for _, bad in found))
    return (f"Noreply addresses: commit{'s' if len(found) > 1 else ''} {shown} "
            f"{'carry an address that is' if len(found) > 1 else 'carries an address that is'} not a GitHub "
            f"noreply address. Fix: {SET_ADDRESS}, rewrite the pull request's commits with `{rewrite}`, "
            "and push with `--force-with-lease`.")


def exempt(path: str) -> bool:
    # Documentation by either classifier CI uses (`is_docs` for the Rust
    # lanes, `is_documentation_path` for the docs lane and direct docs
    # merges), less the files the installer ships to users.
    docs = (is_docs(path) or is_documentation_path(path)) and not is_documentation_excluded(path)
    return docs or TEST_PATH.fullmatch(path) is not None


def release_cut(changes: list[tuple[str, str]]) -> bool:
    """`ops/assemble_changelog.py` folds the fragments into CHANGELOG.md and
    deletes them; a direct CHANGELOG.md edit deletes none."""
    return (("M", "CHANGELOG.md") in changes
            and any(status == "D" and FRAGMENT.fullmatch(path) for status, path in changes))


def changelog_problems(changes: Iterable[tuple[str, str]], commits: Iterable[Mapping]) -> list[str]:
    """`changes` are (status, path) pairs of the net diff; `commits` the
    pull request's commits as the compare API lists them."""
    changes = list(changes)
    if release_cut(changes) or any(status != "D" and FRAGMENT.fullmatch(path) for status, path in changes):
        return []
    needing = [path for _, path in changes if not exempt(path)]
    if not needing:
        return []
    bare = False
    for item in commits:
        for match in NONE_LINE.finditer(str((item.get("commit") or {}).get("message") or "")):
            if NONE_REASON.fullmatch(match.group(1)):
                return []
            bare = True
    shown = ", ".join(needing[:SHOWN]) + (f" and {len(needing) - SHOWN} more" if len(needing) > SHOWN else "")
    if bare:
        return [f"Changelog: a commit has a `Changelog: none` line with no reason after a dash or colon, "
                f"and the pull request changes {shown}. Fix: give the reason on that line, as "
                f"`{SIGNAL}`, or add a changelog.d/ fragment."]
    return [f"Changelog: this pull request changes {shown} and adds no changelog.d/ fragment. "
            "Fix: add changelog.d/<YYYY-MM-DD>-<slug>.md (format: changelog.d/README.md), or, if "
            f"the change needs none, put the line `{SIGNAL}` in a commit message."]


def from_fork(event: Mapping) -> bool:
    """True unless the head branch is in the base repository; a deleted
    fork leaves the head repository null, and counts as a fork."""
    pull = event.get("pull_request") or {}
    head_repo = ((pull.get("head") or {}).get("repo") or {}).get("full_name")
    return head_repo is None or head_repo != ((pull.get("base") or {}).get("repo") or {}).get("full_name")


def annotation(kind: str, text: str) -> str:
    """A GitHub Actions workflow command, escaped so the text shows as written."""
    escaped = text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
    return f"::{kind}::{escaped}"


def skip_reason(event: Mapping) -> str | None:
    pull = event.get("pull_request")
    if not isinstance(pull, Mapping):
        return "not a pull request"
    ref = str((pull.get("head") or {}).get("ref") or "")
    if ref.startswith(BATCH_PREFIX) and not from_fork(event):
        return f"{ref} is an integration batch; `ops/integrate.py build` checked each member before merging it"
    return None


def opened_by_bot(event: Mapping) -> bool:
    return ((event.get("pull_request") or {}).get("user") or {}).get("type") == "Bot"


COMMIT_FIELDS = (("commit", "author", "email"), ("commit", "committer", "email"), ("commit", "message"))


def unreadable(item: object) -> str | None:
    """Why a listed commit cannot be checked: a field the checks read that is
    absent or not text is unknown, never an empty address or message (which
    would fail the commit with a false cause), or None."""
    if not isinstance(item, Mapping) or not isinstance(item.get("sha"), str) or not item["sha"]:
        return f"a listed commit has no readable `sha` ({item!r:.80})"
    for path in COMMIT_FIELDS:
        value: object = item
        for key in path:
            value = value.get(key) if isinstance(value, Mapping) else None
        if not isinstance(value, str):
            return f"commit {item['sha'][:12]} has no readable `{'.'.join(path)}`"
    return None


def pull_request_commits(get: Get, repo: str, base: str, head: str) -> list[Mapping]:
    """Every commit `head` adds to `base`, read page by page; a listing that
    stops short of the stated total, or repeats a commit, or lists a commit
    missing a field the checks read, fails rather than checking part."""
    commits: dict[str, Mapping] = {}
    total = None
    page = 1
    while total is None or page <= -(-total // PAGE):
        body = get(f"/repos/{repo}/compare/{base}...{head}?per_page={PAGE}&page={page}")
        if not isinstance(body, Mapping) or not isinstance(body.get("total_commits"), int):
            raise ApiError(f"no comparison of {base[:12]}...{head[:12]}")
        total = body["total_commits"]
        listed = body.get("commits")
        if not isinstance(listed, list) or not listed:
            break
        for item in listed:
            if problem := unreadable(item):
                raise ApiError(f"{problem} in {base[:12]}...{head[:12]}")
            commits[item["sha"]] = item
        page += 1
    if len(commits) != total:
        raise ApiError(f"listed {len(commits)} distinct of {total} commits in {base[:12]}...{head[:12]}")
    return list(commits.values())


def evaluate(changes: Iterable[tuple[str, str]], commits: Iterable[Mapping], *,
             fork: bool, bot: bool) -> tuple[list[str], list[str]]:
    """(problems, warnings) of one pull request: the one verdict the guards
    step and `ops/integrate.py build` both act on. A fork's address problems
    are warnings; a bot's pull request skips the changelog check."""
    commits = list(commits)
    problems = author_problems(commits)
    warnings: list[str] = []
    if fork:
        warnings, problems = problems, []
    if not bot:
        problems += changelog_problems(changes, commits)
    return problems, warnings


def git(*args: str, cwd: Path = ROOT) -> str:
    return subprocess.check_output(["git", *args], cwd=cwd, timeout=45).decode("utf-8", "replace")


def net_changes(cwd: Path = ROOT, old: str = "HEAD^1", new: str = "HEAD") -> list[tuple[str, str]]:
    """(status, path) of `new` against `old`: by default the merge commit
    against its base parent; `build` passes the member's merge tree."""
    raw = git("diff", "--name-status", "-z", "--no-renames", old, new, "--", cwd=cwd)
    fields = raw.split("\0")[:-1] if raw else []
    if len(fields) % 2:
        raise ValueError("malformed git diff --name-status output")
    return list(zip(fields[0::2], fields[1::2]))


def main(env: Mapping[str, str] = os.environ, get: Get | None = None, cwd: Path = ROOT) -> int:
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    reason = skip_reason(event)
    if reason:
        print(f"pull request checks skipped: {reason}")
        return 0
    try:
        base, head = git("rev-parse", "HEAD^1", cwd=cwd).strip(), git("rev-parse", "HEAD^2", cwd=cwd).strip()
        changes = net_changes(cwd)
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired, ValueError) as error:
        print(f"Could not read the pull request's merge commit and its parents ({error}). Fix: the step "
              "needs the pull_request event's merge checkout with fetch-depth: 2 (actions/checkout).",
              file=sys.stderr)
        return 1
    get = get or github_get(env["GITHUB_TOKEN"], env.get("GITHUB_API_URL", "https://api.github.com"))
    try:
        commits = pull_request_commits(get, env["GITHUB_REPOSITORY"], base, head)
    except (ApiError, OSError, ValueError) as error:
        print(f"Could not read this pull request's commits ({error}). Fix: rerun the job if GitHub "
              "had an outage or a timeout; an HTTP 4xx, a short listing or a commit missing a field "
              "repeats on a rerun and needs "
              "the maintainer to look at the comparison of the base and head commits.", file=sys.stderr)
        return 1
    bot = opened_by_bot(event)
    problems, warnings = evaluate(changes, commits, fork=from_fork(event), bot=bot)
    warned = len(warnings)
    if warned:
        for index, problem in enumerate(warnings):
            text = FORK_WARNING + problem
            print(annotation("warning", text) if index < ANNOTATED else text)
        if warned > ANNOTATED:
            print(annotation("warning", f"{FORK_WARNING}{warned - ANNOTATED} more commits have an address that "
                             "is not a GitHub noreply address; the step log lists each one."))
    if bot:
        print("changelog check skipped: a bot opened this pull request and cannot add a fragment")
    for problem in problems:
        print(problem, file=sys.stderr)
    if not problems:
        addresses = (f"{warned} address warning(s) above, which do not fail a fork pull request"
                     if warned else "noreply addresses")
        print(f"{len(commits)} commit(s): {addresses}; changelog fragment present or not needed")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
