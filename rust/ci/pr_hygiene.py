"""Pull request checks for ci.yml's guards job: a changelog fragment, or a
stated reason for none, and GitHub noreply commit addresses.

Two written rules had no mechanical check: a behaviour change adds a
`changelog.d/` fragment (CLAUDE.md "Shipping checklist" item 1;
tests/test_changelog_fragments.py checks only a fragment's format), and
commits use a GitHub noreply address ("Repo hygiene").

- **Changelog.** The pull request's net diff (its merge commit against the
  base parent, as `scope` reads it) needs an added or edited
  `changelog.d/*.md` fragment unless every changed path is documentation
  (`is_docs`, the docs-only rule) or test code or test data (`TEST_PATH`:
  `tests/`, `test_*.py`, Rust test files, the harnesses and fixtures under
  `rust/`). A release cut, which folds the fragments into CHANGELOG.md
  (deleting fragments and editing CHANGELOG.md), needs none. Any other
  change that needs none says so in a commit message line
  `Changelog: none — <reason>` (a hyphen or colon also separates), with a
  reason.
- **Noreply addresses.** Each commit the pull request adds (the compare of
  its base and head, so master commits merged forward are not counted)
  has an author and a committer address of the form
  `[<id>+]<login>@users.noreply.github.com` or GitHub's own
  `noreply@github.com`. CI sees a commit only after it is pushed, so this
  is a backstop that keeps such a commit off master, not prevention.

Integration batches (`integrate/*`) are not checked: their members carry
the fragments and passed these checks on their own pull requests. Fork
pull requests are checked like any other; the job's read-only token is
enough.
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

from .parity_scope import is_docs

ROOT = Path(__file__).resolve().parents[2]
PAGE = 100
NOREPLY = re.compile(
    r"(?:\d+\+)?[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})(?:\[bot\])?@users\.noreply\.github\.com")
GITHUB_ITSELF = "noreply@github.com"
FRAGMENT = re.compile(r"changelog\.d/(?!README\.md$)[^/]+\.md")
# Test code and test data: the written rule exempts test-only changes.
TEST_PATH = re.compile(
    r"tests/.+"
    r"|(?:.+/)?test_[A-Za-z0-9_]*\.py"
    r"|rust/(?:.+/)?tests/.+|rust/.+/tests\.rs|rust/.+_tests\.rs"
    r"|rust/(?:daemon/harness|cli_harness|harness_support|extractor_harness)/.+"
    r"|rust/(?:.+/)?fixtures/.+")
NONE_LINE = re.compile(r"(?im)^[ \t]*changelog:[ \t]*none\b(.*)$")
NONE_REASON = re.compile(r"[ \t]*[-—–:][ \t]*(\S.*)")
SIGNAL = "Changelog: none — <reason>"
SHOWN = 8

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


def author_problems(commits: Iterable[Mapping]) -> list[str]:
    problems = []
    for item in commits:
        sha = str(item.get("sha", ""))[:12]
        for role in ("author", "committer"):
            email = str(((item.get("commit") or {}).get(role) or {}).get("email") or "")
            if not noreply(email):
                problems.append(
                    f"Commit {sha}: the {role} address {mask(email)} is not a GitHub noreply address. "
                    "Fix: set `git config user.email <id>+<login>@users.noreply.github.com` "
                    "(GitHub's Settings > Emails shows yours), rewrite the pull request's commits with "
                    "`git rebase --exec 'git commit --amend --no-edit --reset-author' <base>`, and force-push. "
                    "The old commit stays readable through this pull request's refs, so a private "
                    "address that was pushed is already public.")
    return problems


def exempt(path: str) -> bool:
    return is_docs(path) or TEST_PATH.fullmatch(path) is not None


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
        return [f"Changelog: a commit says `Changelog: none` without a reason, and the pull request "
                f"changes {shown}. Fix: give the reason on that line, as `{SIGNAL}`, or add a "
                "changelog.d/ fragment."]
    return [f"Changelog: this pull request changes {shown} and adds no changelog.d/ fragment. "
            "Fix: add changelog.d/<YYYY-MM-DD>-<slug>.md (format: changelog.d/README.md), or, if "
            f"the change needs none, put the line `{SIGNAL}` in a commit message."]


def skip_reason(event: Mapping) -> str | None:
    pull = event.get("pull_request")
    if not isinstance(pull, Mapping):
        return "not a pull request"
    ref = str((pull.get("head") or {}).get("ref") or "")
    if ref.startswith(BATCH_PREFIX):
        return f"{ref} is an integration batch; its members were checked on their own pull requests"
    return None


def pull_request_commits(get: Get, repo: str, base: str, head: str) -> list[Mapping]:
    """Every commit `head` adds to `base`, read page by page; a listing that
    stops short of the stated total fails rather than checking part."""
    commits: list[Mapping] = []
    total = None
    page = 1
    while total is None or len(commits) < total:
        body = get(f"/repos/{repo}/compare/{base}...{head}?per_page={PAGE}&page={page}")
        if not isinstance(body, Mapping) or not isinstance(body.get("total_commits"), int):
            raise ApiError(f"no comparison of {base[:12]}...{head[:12]}")
        total = body["total_commits"]
        listed = body.get("commits")
        if not isinstance(listed, list) or not listed:
            break
        commits.extend(listed)
        page += 1
    if len(commits) != total:
        raise ApiError(f"listed {len(commits)} of {total} commits in {base[:12]}...{head[:12]}")
    return commits


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=ROOT, timeout=45).decode("utf-8")


def net_changes() -> list[tuple[str, str]]:
    """(status, path) of the merge commit against its base parent."""
    raw = git("diff", "--name-status", "-z", "--no-renames", "HEAD^1", "HEAD", "--")
    fields = raw.split("\0")[:-1] if raw else []
    if len(fields) % 2:
        raise ValueError("malformed git diff --name-status output")
    return list(zip(fields[0::2], fields[1::2]))


def main(env: Mapping[str, str] = os.environ) -> int:
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    reason = skip_reason(event)
    if reason:
        print(f"pull request checks skipped: {reason}")
        return 0
    base, head = git("rev-parse", "HEAD^1").strip(), git("rev-parse", "HEAD^2").strip()
    try:
        commits = pull_request_commits(
            github_get(env["GITHUB_TOKEN"], env.get("GITHUB_API_URL", "https://api.github.com")),
            env["GITHUB_REPOSITORY"], base, head)
    except ApiError as error:
        print(f"Could not read this pull request's commits ({error}). Fix: rerun the job; "
              "a GitHub API outage is the usual cause.", file=sys.stderr)
        return 1
    problems = author_problems(commits) + changelog_problems(net_changes(), commits)
    for problem in problems:
        print(problem, file=sys.stderr)
    if not problems:
        print(f"{len(commits)} commit(s): noreply addresses; changelog fragment present or not needed")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
