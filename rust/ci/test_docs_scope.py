"""Docs-only scope decisions for CI and Rust shim."""

import ast
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys

import pytest
import yaml

from ops import ci_batch_passed, ci_push_passed
from rust.ci import docs_scope
from rust.ci.ci_budget import Evaluator, condition_text
from rust.ci.parity_scope import DOCUMENT_DIRECTORY_EXCLUSIONS, RUST_PLAN_DOCS


ROOT = Path(__file__).resolve().parents[2]
MASTER = "refs/heads/master"
CI_JOBS = ("guards", "test", "test-lite-windows", "test-lite-macos",
           "test-windows-nightly", "frontend")
RUST_JOBS = ("rust", "candidate", "candidate-harness", "fixtures", "daemon-image")
RUST_CHECKS = ("Rust / ubuntu-latest", "Rust / windows-latest")


def workflow(name):
    return yaml.safe_load((ROOT / ".github/workflows" / name).read_text(encoding="utf-8"))


@pytest.mark.parametrize("name", ["ci.yml", "rust.yml"])
def test_scope_uses_the_shared_documentation_classifier(name):
    assert any("python3 -m rust.ci.docs_scope" in step.get("run", "")
               for step in workflow(name)["jobs"]["scope"]["steps"])


def test_only_the_documentation_step_runs_for_a_docs_verdict():
    steps = workflow("ci.yml")["jobs"]["guards"]["steps"]
    guarded = {step["name"]: step["if"] for step in steps if step.get("name") in docs_scope.GUARDS_STEPS}
    # Each also skips on a master push whose merged batch passed guards on
    # the same tree (tests/test_ci_batch_passed.py).
    skip = "!contains(fromJSON(needs.scope.outputs.batch_passed || '[]'), 'guards')"
    assert guarded == {"Tree-wide guards": "${{ needs.scope.outputs.docs != 'docs' && " + skip + " }}",
                       "Documentation guards and readers":
                           "${{ (needs.scope.outputs.docs == 'docs' || needs.scope.outputs.rust_docs == 'true') && "
                           + skip + " }}",
                       "Live tests that read rust/ files":
                           "${{ (needs.scope.outputs.rust_only == 'true' || needs.scope.outputs.rust_docs == 'true') && "
                           + skip + " }}"}


class ScopeOutputs(Evaluator):
    def __init__(self, event, outputs):
        super().__init__(event, ["scope"], set())
        self.outputs = outputs

    def lookup(self, path):
        if path[:3] == ["needs", "scope", "outputs"]:
            return self.outputs.get(path[3], "")
        if path == ["needs", "scope", "result"]:
            return self.outputs.get("scope_result", "success")
        return super().lookup(path)

    def call(self, name):
        if name == "fromJSON":
            self.take()
            data = self.disjunction()
            assert self.peek(")")
            self.take()
            return json.loads(data)
        return super().call(name)


def selected_lanes(name, jobs, event, outputs):
    conditions = workflow(name)["jobs"]
    evaluate = ScopeOutputs(event, outputs)
    return {job for job in jobs if evaluate.run(condition_text(conditions[job]["if"]))}


@pytest.fixture
def repo(tmp_path, monkeypatch):
    if sys.platform == "win32":
        pytest.skip("the workflow scope jobs run on Ubuntu with Bash")
    root = tmp_path / "checkout"
    root.mkdir()
    monkeypatch.setattr(docs_scope, "ROOT", root)
    docs_scope.git("init", "-q", "-b", "master")
    docs_scope.git("config", "user.name", "CI scope test")
    docs_scope.git("config", "user.email", "scope@example.com")

    def commit(*paths):
        for relative in paths:
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("change\n", encoding="utf-8")
        docs_scope.git("add", "-A")
        docs_scope.git("commit", "-q", "-m", "fixture")
        return docs_scope.git("rev-parse", "HEAD").strip()

    base = commit("initial.txt")
    return root, base, commit


def ci_outputs(root, tmp_path, env, before):
    job = workflow("ci.yml")["jobs"]["scope"]
    output = tmp_path / "ci-output"
    step_outputs = {}
    for step in job["steps"]:
        if step.get("id") == "scope":
            subprocess.run(["bash", "-eo", "pipefail", "-c", step["run"]], cwd=root,
                           env={**os.environ, **env, "BEFORE": before,
                                "GITHUB_OUTPUT": str(output)}, check=True, capture_output=True, text=True)
            step_outputs["scope"] = dict(line.split("=", 1) for line in output.read_text().splitlines())
        if step.get("id") == "docs" and env["EVENT_NAME"] in ("push", "pull_request"):
            decision, tests = docs_scope.docs_selection(env)
            rust_docs, tests = (False, tests) if decision != "other" else docs_scope.rust_docs_selection(env)
            step_outputs["docs"] = {"decision": decision, "docs_tests": json.dumps(tests),
                                    "rust_docs": str(rust_docs).lower()}

    class JobOutputs(ScopeOutputs):
        def lookup(self, path):
            if path[0] == "steps":
                return step_outputs.get(path[1], {}).get(path[3], "")
            return super().lookup(path)

    evaluator = JobOutputs(env["EVENT_NAME"], {})
    resolved = {name: evaluator.run(condition_text(job["outputs"][name]))
                for name in ("python", "rust_only", "docs", "rust_docs")}
    if resolved["docs"] != "docs":
        resolved.pop("docs")
    if resolved["rust_docs"] != "true":
        resolved.pop("rust_docs")
    return {name: value for name, value in resolved.items() if value}, step_outputs.get("docs", {}).get("decision")


@pytest.mark.parametrize("case, expected", [
    ("merge", "docs"),
    ("direct", "docs"),
    ("multiple-shallow", "docs"),
    ("rust-multiple-shallow", "other"),
    ("rust-only-push", "other"),
    ("rust-plan-api-failure", "unknown"),
    ("rust-plan-docs", "docs"),
    ("python", "other"),
    ("workflow", "other"),
    ("installer-input", "other"),
    ("frontend-asset", "other"),
    ("census", "other"),
    ("earlier-code", "other"),
    ("batch-passed", "other"),
    ("batch-different-tree", "other"),
    ("merge-api-empty", "unknown"),
    ("multiple-associated-prs", "unknown"),
    ("wrong-pr-base", "unknown"),
    ("wrong-pr-merge", "unknown"),
    ("unmerged-pr", "unknown"),
    ("api-failure", "unknown"),
    ("bad-api-shape", "unknown"),
    ("missing-before", "unknown"),
    ("equal-endpoints", "unknown"),
    ("wrong-github-sha", "unknown"),
    ("force-zero-commits", "unknown"),
    ("missing-shallow-base", "unknown"),
    ("symlink-added", "other"),
    ("symlink-deleted", "other"),
    ("gitlink-added", "other"),
])
def test_master_push_lanes(repo, tmp_path, monkeypatch, case, expected):
    root, before, commit = repo
    paths = ["docs/example.md"]
    if case == "rust-only-push":
        paths = ["rust/first.rs"]
    if case.startswith("rust-plan-"):
        # A real plan path receives the legacy Rust-only verdict.
        paths = [min(RUST_PLAN_DOCS)]
    mixed = {"python": "helper.py", "workflow": ".github/workflows/rust.yml",
             "installer-input": "examples/CLAUDE.memory.md",
             "frontend-asset": "frontend/public/vendor/README.md",
             "census": "rust/producer-census.json"}
    if case in mixed:
        paths.append(mixed[case])
    if case in ("multiple-shallow", "earlier-code"):
        commit("docs/overview.md" if case == "multiple-shallow" else "helper.py")
    if case == "rust-multiple-shallow":
        commit("rust/first.rs")
        paths = ["rust/second.rs"]
    merge = case in ("merge", "batch-passed", "batch-different-tree", "merge-api-empty",
                     "multiple-associated-prs", "wrong-pr-base", "wrong-pr-merge", "unmerged-pr")
    if merge:
        docs_scope.git("switch", "-q", "-c", "docs-topic")
        commit(*paths)
        docs_scope.git("switch", "-q", "master")
        # This code was on master before the push. Comparing the merge to
        # the docs branch parent would incorrectly include it.
        before = commit("prior.py")
        docs_scope.git("merge", "-q", "--no-ff", "-m", "merge docs", "docs-topic")
        after = docs_scope.git("rev-parse", "HEAD").strip()
        assert docs_scope.git("rev-parse", "HEAD^1").strip() == before
    elif case.startswith("symlink-"):
        doc = root / paths[0]
        doc.parent.mkdir()
        doc.symlink_to("../initial.txt")
        docs_scope.git("add", "--", paths[0])
        docs_scope.git("commit", "-qm", "add docs symlink")
        if case == "symlink-deleted":
            before = docs_scope.git("rev-parse", "HEAD").strip()
            docs_scope.git("rm", "--", paths[0])
            docs_scope.git("commit", "-qm", "remove docs symlink")
        after = docs_scope.git("rev-parse", "HEAD").strip()
    elif case == "gitlink-added":
        docs_scope.git("update-index", "--add", "--cacheinfo", f"160000,{before},{paths[0]}")
        docs_scope.git("commit", "-qm", "add docs gitlink")
        after = docs_scope.git("rev-parse", "HEAD").strip()
    else:
        after = commit(*paths)

    if case in ("multiple-shallow", "rust-multiple-shallow"):
        shallow = tmp_path / "shallow"
        docs_scope.git("clone", "-q", "--depth=2", root.as_uri(), str(shallow))
        monkeypatch.setattr(docs_scope, "ROOT", shallow)
        root = shallow
        with pytest.raises(subprocess.CalledProcessError):
            docs_scope.git("cat-file", "-e", f"{before}^{{commit}}")

    event = tmp_path / "event.json"
    payload = {"ref": MASTER, "before": before, "after": after, "forced": False}
    if case == "missing-before":
        del payload["before"]
    if case == "equal-endpoints":
        payload["before"] = after
    if case == "force-zero-commits":
        payload.update(forced=True, before="0" * 40, commits=[])
    if case == "missing-shallow-base":
        payload["before"] = "2" * 40
    event.write_text(json.dumps(payload), encoding="utf-8")
    env = {"EVENT_NAME": "push", "HEAD_REF": "docs/topic",
           "GITHUB_EVENT_NAME": "push", "GITHUB_REF": MASTER,
           "GITHUB_SHA": before if case == "wrong-github-sha" else after,
           "GITHUB_EVENT_PATH": str(event), "GITHUB_TOKEN": "fixture",
           "GITHUB_API_URL": "https://api.example.com", "GITHUB_REPOSITORY": "example/repo"}

    batch_head = "a" * 40
    workflow_path = ".github/workflows/ci.yml"
    batch_ref = "integrate/fixture"
    pulls = [{"number": 1, "base": {"ref": "master"}, "merged_at": "2026-11-18T00:00:00Z",
              "merge_commit_sha": after, "head": {"ref": batch_ref if case.startswith("batch-") else "docs-topic",
                                                "sha": batch_head, "repo": {"full_name": "example/repo"}}}] if merge else []
    if case == "multiple-associated-prs":
        pulls.append({**pulls[0], "number": 2})
    if case == "wrong-pr-base":
        pulls[0]["base"]["ref"] = "topic"
    if case == "wrong-pr-merge":
        pulls[0]["merge_commit_sha"] = before
    if case == "unmerged-pr":
        pulls[0]["merged_at"] = None

    def get(path):
        if path.endswith("/pulls"):
            if case in ("api-failure", "rust-plan-api-failure"):
                raise ci_batch_passed.ApiError("HTTP 503")
            if case == "merge-api-empty":
                return []
            return {"unexpected": []} if case == "bad-api-shape" else pulls
        if path.endswith(f"/git/commits/{batch_head}"):
            return {"tree": {"sha": "different" if case == "batch-different-tree" else "same"}}
        if path.endswith(f"/git/commits/{after}"):
            return {"tree": {"sha": "same"}}
        if "/actions/workflows/ci.yml/runs?" in path:
            return {"workflow_runs": [{"path": workflow_path, "event": "pull_request", "head_sha": batch_head,
                                       "head_branch": batch_ref, "head_repository": {"full_name": "example/repo"},
                                       "status": "completed", "id": 1, "run_attempt": 1}]}
        assert "/actions/runs/1/attempts/1/jobs?" in path
        return {"total_count": 1, "jobs": [{"name": "test", "head_sha": batch_head,
                                           "status": "completed", "conclusion": "success"}]}

    reports = []
    monkeypatch.setattr(docs_scope, "github_get", lambda token, url: get)
    monkeypatch.setattr(docs_scope, "report_census", reports.append)
    ci, push = ci_outputs(root, tmp_path, env, payload.get("before", ""))
    assert push == expected
    passed, _ = ci_batch_passed.decide(get, repo="example/repo", event="push",
                                       ref=MASTER, sha=after, workflow=workflow_path)
    ci["batch_passed"] = json.dumps(passed)
    full, rust = docs_scope.rust_scope(env)
    rust_outputs = {"full": str(full).lower(), "rust": str(rust).lower()}

    fast = {"frontend"}
    python_checks = {"test", "test-lite-windows", "test-lite-macos"}
    rust_only = case in ("rust-only-push", "rust-plan-api-failure")
    ci_expected = {"guards"} if expected == "docs" else fast | ({"guards"} if rust_only else python_checks)
    if case == "batch-passed":
        ci_expected.remove("test")
    assert selected_lanes("ci.yml", CI_JOBS, "push", ci) == ci_expected
    assert ci.get("rust_only") == ("true" if rust_only else None)
    assert selected_lanes("rust.yml", RUST_JOBS, "push", rust_outputs) == (
        set() if expected == "docs" else set(RUST_JOBS))
    assert reports == ([env] if expected == "docs" else [])


def test_rust_only_batch_pull_request_keeps_its_reader_guards(repo, tmp_path):
    root, before, commit = repo
    commit("rust/first.rs")
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "integrate/fixture"}
    ci, _ = ci_outputs(root, tmp_path, env, before)
    assert ci == {"python": "false", "rust_only": "true"}
    assert selected_lanes("ci.yml", CI_JOBS, "pull_request", ci) == {"guards", "frontend"}


def test_scheduled_scope_keeps_the_full_lanes(repo, tmp_path):
    root, before, _ = repo
    env = {"EVENT_NAME": "schedule"}
    ci, _ = ci_outputs(root, tmp_path, env, before)
    assert ci == {"python": "true"}
    assert selected_lanes("ci.yml", CI_JOBS, "schedule", ci) == set(CI_JOBS) - {"guards"}
    assert docs_scope.rust_scope(env) == (True, True)
    assert selected_lanes("rust.yml", RUST_JOBS, "schedule", {"full": "true", "rust": "true"}) == set(RUST_JOBS)


@pytest.mark.parametrize("generated_census", [False, True])
def test_ordinary_docs_pull_request_keeps_the_fast_lanes(repo, tmp_path, generated_census):
    root, before, commit = repo
    paths = ["docs/example.md"]
    if generated_census:
        paths.append(docs_scope.CENSUS)
    sha = commit(*paths)
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "docs/example", "GITHUB_SHA": sha}
    ci, _ = ci_outputs(root, tmp_path, env, before)
    assert selected_lanes("ci.yml", CI_JOBS, "pull_request", ci) == {"guards"}
    full, rust = docs_scope.rust_scope(env)
    assert (full, rust) == (False, False)
    assert not selected_lanes("rust.yml", RUST_JOBS, "pull_request", {"full": "false", "rust": "false"})


READER = 'fn guide() { read(Path::new(env!("CARGO_MANIFEST_DIR")).join("%s")) }\n'


@pytest.mark.parametrize("literal, runs", [
    ("../../docs/guide/dreaming.md", True),
    ("../../docs/guide", True),
    ("../../docs/", True),
    ("docs/guide/dreaming.md", True),
    # Near misses: the whole checkout, another guide, and a message that only
    # names the guide, as many errors do.
    ("../..", False),
    ("../../docs/guide/configuration.md", False),
    ("see docs/guide/dreaming.md (Models)", False),
])
@pytest.mark.parametrize("lane", ["docs", "legacy"])
def test_a_document_a_rust_source_reads_runs_the_rust_job(repo, literal, runs, lane):
    # A change to one line of the dreaming guide broke a Rust test that no
    # job of the pull request ran (issue #2186).
    root, _, commit = repo
    (root / "rust/daemon/src").mkdir(parents=True)
    (root / "rust/daemon/src/guide_tests.rs").write_text(READER % literal, encoding="utf-8")
    commit()
    head = commit("docs/guide/dreaming.md")
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "docs/example", "GITHUB_SHA": head}
    outputs = docs_scope.rust_scope(env, docs=lane == "docs")
    assert outputs == (False, runs)
    # No candidate build and no parity matrix; the required Parity checks
    # run and judge the Rust job.
    lanes = selected_lanes("rust.yml", RUST_JOBS, "pull_request",
                           {"full": "false", "rust": str(outputs[1]).lower(), "docs": str(not outputs[1]).lower()})
    assert ("rust" in lanes) is runs and not {"candidate", "parity-checks"} & lanes


def test_the_rule_finds_the_guide_the_daemons_test_reads():
    # In the real tree: rust/daemon/src/dream/stall_tests.rs reads the guide.
    # Fixtures write a README.md of their own, which is not the checkout's.
    assert docs_scope.rust_reads(["docs/guide/dreaming.md", "README.md"]) == ["docs/guide/dreaming.md"]


@pytest.mark.parametrize("paths, docs_lane, legacy", [
    (["evals/README.md"], True, False),
    (["evals/RUST-DRIVERS.md", "llms-full.txt"], True, False),
    (["docs/example.md", docs_scope.CENSUS], True, True),
    (["evals/prompts/extract.md"], False, False),
    (["evals/README.md", "evals/harness.py"], False, False),
    ([docs_scope.CENSUS], False, False),
])
def test_pull_request_rust_verdict_is_the_shared_predicate(repo, paths, docs_lane, legacy):
    # ops/integrate.py build admits on pull_request_skips_rust: it must be
    # what rust_scope decides, with and without the docs lane selected.
    root, _, commit = repo
    sha = commit(*paths)
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "docs/example", "GITHUB_SHA": sha}
    assert docs_scope.pull_request_skips_rust(paths, True) is (docs_lane or legacy)
    assert docs_scope.pull_request_skips_rust(paths, True, docs_lane=False) is legacy
    assert docs_scope.pull_request_skips_rust(paths, False) is False
    assert docs_scope.rust_scope(env) == (False, not (docs_lane or legacy))
    assert docs_scope.rust_scope(env, docs=False) == (False, not legacy)


def test_docs_guard_selection_keeps_the_named_guards_and_touched_readers(repo, tmp_path):
    root, before, commit = repo
    files = {"test_reader.py": "def test_doc(): assert 'guide-page.md'\n",
             "test_unrelated.py": "def test_example(): assert 'other-page.md'\n",
             "test_synthetic.py": "def fixture(tmp_path): (tmp_path / 'guide-page.md').write_text('fixture')\n"}
    (root / "tests").mkdir()
    for name, source in files.items():
        (root / "tests" / name).write_text(source, encoding="utf-8")
    commit("initial-two.txt")
    head = commit("docs/guide/guide-page.md")
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "docs/example", "GITHUB_SHA": head}
    decision, targets = docs_scope.docs_selection(env)
    assert decision == "docs"
    assert set(targets) == {
        "tests/test_release_ux.py", "tests/test_llms_txt.py", "tests/test_atlas_currency.py",
        "tests/test_eval_evidence.py", "tests/test_i18n_readme.py", "tests/test_claude_md_citations.py",
        "tests/test_extractor_model_lists.py", "tests/test_reader.py::test_doc", "tests/test_plugin_packaging.py",
        "rust/test_producer_census.py::test_current_tree_census_has_real_producer_floors",
        "rust/test_producer_census.py::test_snapshot_is_independent_of_source_commit_history",
    }


@pytest.mark.parametrize("code", ["helper.py", "docs/example.py", "tests/guide.md",
                                  "ops/usage.md", "plugin/hooks/usage.md", ".github/workflows/notes.md",
                                  "evals/prompts/sonnet_extractor_v5.md", "examples/CLAUDE.memory.md",
                                  "frontend/public/vendor/README.md", "frontend/dist/vendor/README.md"])
def test_code_paths_cannot_use_the_docs_selection(repo, code):
    _, _, commit = repo
    head = commit("docs/status.md", code)
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "docs/example", "GITHUB_SHA": head}
    assert docs_scope.docs_selection(env) == ("other", [])


@pytest.mark.parametrize("path", ["rust/daemon/divergences.md", "rust/daemon/divergences/README.md"])
def test_divergence_ledger_selection_checks_the_committed_index(repo, path):
    targets = docs_scope.doc_tests([path])
    assert "rust/ci/test_divergences_ledger.py::test_the_committed_ledger_is_the_pointer_and_a_valid_directory" in targets
    round_trip = "rust/ci/test_divergences_ledger.py::test_the_committed_directory_renders_and_parses_back_to_itself"
    assert (round_trip in targets) is path.startswith("rust/daemon/divergences/")


RERANK_READER = ("rust/daemon/harness/test_w2d_rerank_check.py"
                 "::test_the_declared_case_is_the_truncated_lorem_pool_and_its_entry_exists")


def test_renaming_a_divergence_selects_the_rerank_reader(repo):
    from rust.daemon.harness.w2d_rerank_check import DECLARED_TIES

    _, _, commit = repo
    old = DECLARED_TIES[20]
    commit(old)
    docs_scope.git("mv", old, str(Path(old).with_name("renamed-entry.md")).replace(os.sep, "/"))
    head = commit("rust/daemon/divergences/README.md")
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "docs/example", "GITHUB_SHA": head}
    decision, targets = docs_scope.docs_selection(env)
    assert decision == "docs"
    assert RERANK_READER in targets


def test_docs_guard_runner_accepts_the_rerank_reader(monkeypatch):
    monkeypatch.setattr(sys, "argv", ["docs_scope", "tests"])
    monkeypatch.setenv("DOC_TESTS", json.dumps([*docs_scope.DOC_GUARDS, RERANK_READER]))

    def run(argv, *, cwd):
        assert argv[-1] == RERANK_READER
        assert cwd == ROOT
        return 0

    monkeypatch.setattr(subprocess, "call", run)
    with pytest.raises(SystemExit) as result:
        docs_scope.main()
    assert result.value.code == 0


def test_tier_bench_results_keep_the_committed_pilot_reader(repo):
    targets = docs_scope.doc_tests(["evals/subagent_tier_bench/results/board-guard.haiku.1.md"])
    assert "tests/test_subagent_tier_bench.py::test_the_committed_pilot_scores_and_is_scrubbed" in targets


@pytest.mark.parametrize("path", ["rust/PARITY.md", "rust/parity/parity-rows/config-load.md"])
def test_parity_docs_keep_the_committed_register_readers(repo, path):
    targets = docs_scope.doc_tests([path])
    assert "rust/test_contract_inventory.py" in targets
    assert "rust/ci/test_parity_ledger.py::test_the_committed_register_is_the_pointer_and_a_valid_directory" in targets


def test_docs_image_does_not_select_census_source_readers(repo):
    targets = docs_scope.doc_tests(["docs/images/example.png"])
    assert not any(target.startswith("rust/test_producer_census.py") for target in targets)


def test_unreadable_reader_selection_keeps_legacy_pr_lanes(repo, tmp_path, monkeypatch):
    root, before, commit = repo
    head = commit("docs/status.md")
    env = {"EVENT_NAME": "pull_request", "HEAD_REF": "docs/example", "GITHUB_SHA": head}

    def refuse(_):
        raise ValueError("unreadable reader")

    monkeypatch.setattr(docs_scope, "doc_tests", refuse)
    ci, decision = ci_outputs(root, tmp_path, env, before)
    assert decision == "unknown"
    assert selected_lanes("ci.yml", CI_JOBS, "pull_request", ci) == {"guards", "frontend"}


@pytest.mark.parametrize("event", ["push", "pull_request"])
def test_docs_verdict_skips_both_static_required_parity_contexts(event):
    jobs = workflow("rust.yml")["jobs"]
    for name, os_name in (("parity", "ubuntu-latest"), ("parity-windows", "windows-latest")):
        job = jobs[name]
        assert job["name"] == f"Parity / {os_name}"
        assert "strategy" not in job
        condition = condition_text(job["if"])
        assert ScopeOutputs(event, {"docs": "true"}).run(condition) is False
        assert ScopeOutputs(event, {"docs": "true", "scope_result": "failure"}).run(condition) is True
        assert ScopeOutputs(event, {"docs": "false"}).run(condition) is True


@pytest.mark.parametrize("checks, reuse", [
    ([], False),
    ([RUST_CHECKS[0]], False),
    (list(RUST_CHECKS), True),
])
def test_rust_nightly_only_reuses_a_push_that_ran_rust(checks, reuse):
    steps = workflow("rust.yml")["jobs"]["scope"]["steps"]
    command = shlex.split(next(step for step in steps if step.get("id") == "push")["run"])
    required = tuple(command[index + 1] for index, arg in enumerate(command) if arg == "--require-job-passed")
    assert required == RUST_CHECKS
    sha = "a" * 40
    workflow_path = ".github/workflows/rust.yml"
    run = {"id": 1, "head_sha": sha, "head_branch": "master", "path": workflow_path, "event": "push",
           "head_repository": {"full_name": "example/repo"}, "status": "completed", "conclusion": "success"}

    def get(path):
        if "/jobs?" in path:
            return {"jobs": [{"name": name, "conclusion": "success"} for name in checks]}
        return {"workflow_runs": [run]}

    passed, _ = ci_push_passed.decide(get, repo="example/repo", event="schedule", ref=MASTER,
                                     sha=sha, workflow=workflow_path, require_passed=required)
    assert passed is reuse


def run_push_step(name, schedule, tmp_path, monkeypatch, checks=RUST_CHECKS):
    """The scope job's push step as the runner shell expands it, against a
    successful push on the same SHA that passed ``checks``."""
    step = next(s for s in workflow(name)["jobs"]["scope"]["steps"] if s.get("id") == "push")
    output = tmp_path / "output"
    shell = {"$GITHUB_OUTPUT": str(output)}
    if "EVENT_SCHEDULE" in step.get("env", {}):
        shell["$EVENT_SCHEDULE"] = schedule
    command = [shell.get(word, word) for word in shlex.split(step["run"])]
    assert command[:3] == ["python3", "-m", "ops.ci_push_passed"]
    path = f".github/workflows/{name}"
    sha = "a" * 40
    run = {"id": 1, "head_sha": sha, "head_branch": "master", "path": path, "event": "push",
           "head_repository": {"full_name": "example/repo"}, "status": "completed", "conclusion": "success"}

    def get(api_path):
        if "/jobs?" in api_path:
            return {"jobs": [{"name": job, "conclusion": "success"} for job in checks]}
        return {"workflow_runs": [run]}

    for key, value in {"GITHUB_TOKEN": "token", "GITHUB_REPOSITORY": "example/repo",
                       "GITHUB_EVENT_NAME": "schedule", "GITHUB_REF": MASTER, "GITHUB_SHA": sha}.items():
        monkeypatch.setenv(key, value)
    monkeypatch.setattr(ci_push_passed, "github_get", lambda token, api: get)
    assert ci_push_passed.main(command[3:]) == 0
    return step, output.read_text()


def rust_schedules():
    events = workflow("rust.yml")[True]
    return [entry["cron"] for entry in events["schedule"]]


def test_the_rust_weekly_run_never_reuses_a_push(tmp_path, monkeypatch):
    # Maintainer decision (5 December 2026): the Sunday weekly run replays
    # every Rust and parity job on master's tip, so a parity_scope.py miss
    # surfaces within a week; the weekday nightlies keep reusing a passed push.
    nightly, weekly = rust_schedules()
    assert (nightly, weekly) == ("23 3 * * 1-6", "23 3 * * 0")
    step, written = run_push_step("rust.yml", nightly, tmp_path, monkeypatch)
    assert step["env"]["EVENT_SCHEDULE"] == "${{ github.event.schedule }}"
    command = shlex.split(step["run"])
    allowlist = [command[index + 1] for index, arg in enumerate(command) if arg == "--reuse-schedule"]
    assert allowlist == [nightly]
    assert written == "passed=true\n"
    (tmp_path / "output").unlink()
    assert run_push_step("rust.yml", weekly, tmp_path, monkeypatch)[1] == "passed=false\n"


@pytest.mark.parametrize("schedule", ["", "23 3 * * *", "23 3 * * 1-6 ", "0 0 * * 0"])
def test_an_unknown_rust_schedule_runs_everything(schedule, tmp_path, monkeypatch):
    assert run_push_step("rust.yml", schedule, tmp_path, monkeypatch)[1] == "passed=false\n"


def test_ci_yml_nightly_still_reuses_a_push(tmp_path, monkeypatch):
    # The near miss: ci.yml has one daily schedule and passes no allowlist.
    step, written = run_push_step("ci.yml", "17 15 * * *", tmp_path, monkeypatch, checks=("test",))
    assert "--reuse-schedule" not in shlex.split(step["run"])
    assert written == "passed=true\n"


def test_census_drift_is_visible_in_the_push_summary(tmp_path, monkeypatch):
    message = "producer census is stale (report only); regenerate before using it in a port slice\n"
    summary = tmp_path / "summary"
    env = {"GITHUB_STEP_SUMMARY": str(summary)}

    def census(args, **kwargs):
        assert args[-1] == "--ci-check"
        return message

    monkeypatch.setattr(subprocess, "check_output", census)
    docs_scope.report_census(env)
    assert summary.read_text(encoding="utf-8") == f"### Producer census\n\n{message}\n"


def test_a_census_reporting_error_keeps_the_rust_lanes(monkeypatch):
    def broken_report(_):
        raise subprocess.CalledProcessError(1, "producer_census.py")

    monkeypatch.setattr(docs_scope, "docs_selection", lambda _: ("docs", []))
    monkeypatch.setattr(docs_scope, "report_census", broken_report)
    assert docs_scope.rust_scope({"EVENT_NAME": "push"}) == (True, True)


@pytest.mark.parametrize("reader, fetches", [
    (docs_scope.CENSUS_READERS[0], True),
    (RERANK_READER, False),
])
def test_the_docs_runner_fetches_the_census_pin_only_for_census_readers(monkeypatch, reader, fetches):
    """The guards job checks out one commit; the census's readers need its
    pinned frozen sources, which nothing else does."""
    monkeypatch.setattr(sys, "argv", ["docs_scope", "tests"])
    monkeypatch.setenv("DOC_TESTS", json.dumps([*docs_scope.DOC_GUARDS, reader]))
    fetched = []
    monkeypatch.setattr(docs_scope, "fetch_frozen_sources", lambda root: fetched.append(root))
    monkeypatch.setattr(subprocess, "call", lambda argv, *, cwd: 0)
    with pytest.raises(SystemExit):
        docs_scope.main()
    assert fetched == ([ROOT] if fetches else [])


@pytest.mark.parametrize("path, fetches", [
    ("rust/parity/parity-rows/config-load.md", True),
    ("rust/daemon/divergences/README.md", False),
])
def test_the_docs_runner_fetches_the_contract_pins_only_for_the_parity_register(monkeypatch, path, fetches):
    """A documentation change to the register runs the contract inventory's
    tests, which read two old commits the guards job does not check out."""
    monkeypatch.setattr(sys, "argv", ["docs_scope", "tests"])
    monkeypatch.setenv("DOC_TESTS", json.dumps(docs_scope.doc_tests([path])))
    order = []
    monkeypatch.setattr(docs_scope, "fetch_contract_pins", lambda: order.append("fetch"))
    monkeypatch.setattr(subprocess, "call", lambda argv, *, cwd: order.append("pytest") or 0)
    with pytest.raises(SystemExit):
        docs_scope.main()
    assert order == (["fetch", "pytest"] if fetches else ["pytest"])


def test_the_contract_pins_reach_a_shallow_checkout(tmp_path, monkeypatch):
    from rust import contract_inventory

    def git(folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    origin, checkout, pins = tmp_path / "origin", tmp_path / "checkout", []
    origin.mkdir()
    git(origin, "init", "-q")
    git(origin, "config", "uploadpack.allowAnySHA1InWant", "true")  # as GitHub does
    for text in ("first", "second", "third", "fourth"):
        (origin / "old.py").write_text(text, encoding="utf-8")
        git(origin, "add", "old.py")
        git(origin, "commit", "-q", "-m", text)
        pins.append(git(origin, "rev-parse", "HEAD"))
    git(tmp_path, "clone", "-q", "--depth=1", origin.as_uri(), str(checkout))
    monkeypatch.setattr(docs_scope, "ROOT", checkout)
    monkeypatch.setattr(contract_inventory, "ORACLE", pins[0])
    monkeypatch.setattr(contract_inventory, "PHASE1_ORACLE", pins[1])
    with pytest.raises(subprocess.CalledProcessError):
        git(checkout, "show", f"{pins[0]}:old.py")
    docs_scope.fetch_contract_pins()
    assert [git(checkout, "show", f"{pin}:old.py") for pin in pins[:2]] == ["first", "second"]
    # With both there, as in a full clone, it asks the remote for nothing.
    git(checkout, "remote", "remove", "origin")
    docs_scope.fetch_contract_pins()


def test_the_push_census_report_fetches_the_pin_first(tmp_path, monkeypatch):
    order = []
    monkeypatch.setattr(docs_scope, "fetch_frozen_sources", lambda root: order.append("fetch"))

    def census(args, **kwargs):
        order.append("census")
        return "producer census is current\n"

    monkeypatch.setattr(subprocess, "check_output", census)
    docs_scope.report_census({"GITHUB_STEP_SUMMARY": str(tmp_path / "summary")})
    assert order == ["fetch", "census"]


# -- A batch of only Rust and documentation (maintainer, 22 December 2026) --
# It skips the Python suite lanes as a Rust-only batch does, and runs the
# documents' reader tests in their place.

GUIDE = "docs/guide/dreaming.md"
RUST_FILE = "rust/shim/src/first.rs"
PYTHON_LANES = {"test", "test-lite-windows", "test-lite-macos"}
ALL_GUARDS = {*docs_scope.GUARDS_STEPS}


def guards_steps(outputs):
    """The named guards steps GitHub would run for these scope outputs."""
    evaluate = ScopeOutputs("pull_request", outputs)
    return {step["name"] for step in workflow("ci.yml")["jobs"]["guards"]["steps"]
            if step.get("name") in ALL_GUARDS and evaluate.run(condition_text(step["if"]))}


def batch_env(sha, head_ref="integrate/fixture"):
    return {"EVENT_NAME": "pull_request", "HEAD_REF": head_ref, "GITHUB_SHA": sha}


def test_the_rust_half_is_ci_ymls_own_allowlist():
    step = next(step for step in workflow("ci.yml")["jobs"]["scope"]["steps"] if step.get("id") == "scope")
    assert f"grep -qvE '^{docs_scope.RUST_ONLY.pattern}'" in step["run"]


def test_a_rust_and_docs_batch_skips_the_lanes_and_runs_the_reader_tests(repo, tmp_path):
    root, before, commit = repo
    (root / "tests").mkdir()
    (root / "tests/test_reader.py").write_text("def test_doc(): assert 'dreaming.md'\n", encoding="utf-8")
    before = commit("initial-two.txt")
    sha = commit(RUST_FILE, ".github/workflows/rust.yml", "CHANGELOG.md", GUIDE)
    ci, decision = ci_outputs(root, tmp_path, batch_env(sha), before)
    assert decision == "other"  # rust.yml reads this one: its lanes run
    assert ci == {"python": "false", "rust_docs": "true"}
    assert selected_lanes("ci.yml", CI_JOBS, "pull_request", ci) == {"guards", "frontend"}
    assert guards_steps(ci) == ALL_GUARDS
    assert docs_scope.rust_scope(batch_env(sha)) == (True, True)
    chosen, tests = docs_scope.rust_docs_selection(batch_env(sha))
    assert chosen and set(docs_scope.DOC_GUARDS) < set(tests)
    assert "tests/test_reader.py::test_doc" in tests


def test_a_rust_and_docs_batch_reads_its_documents_under_rust_too(repo):
    _, _, commit = repo
    sha = commit(RUST_FILE, GUIDE, "rust/daemon/divergences/README.md", docs_scope.CENSUS)
    chosen, tests = docs_scope.rust_docs_selection(batch_env(sha))
    assert chosen
    assert {docs_scope.DIVERGENCE_POINTER_READER, RERANK_READER, *docs_scope.CENSUS_READERS} <= set(tests)


@pytest.mark.parametrize("extra", [
    "ops/tool.py", "tests/test_tool.py", "tests/guide.md", "helper.txt", "docs/tool.py", "docs/tool.sh",
    "plugin/commands/dream.md", "plugin/README.md", "Plugin/commands/dream.md", "ops/usage.md",
    "examples/CLAUDE.memory.md", "Examples/claude.memory.md", "evals/prompts/sonnet_extractor_v5.md",
    "examples/hooks.json", ".github/workflows/ci.yml", ".github/workflows/notes.md",
    "frontend/public/vendor/README.md", "frontend/dist/README.md", "frontend/src/app.ts", "Rust/first.rs",
    "docs/\u00e9t\u00e9.md", "rust/shim/src/\u00e9t\u00e9.rs", 'rust/shim/src/a"b.rs', "llms.txt.py",
    # What decides this shortcut never takes it: it judges itself on hosted CI.
    "rust/ci/docs_scope.py", "rust/ci/parity_scope.py", "rust/producer_census.py",
    # Under rust/, but the Python suite's lanes or fixtures rest on them.
    "rust/ci/requirements-tests.txt", "rust/ci/requirements-evals.txt", "rust/ci/pr_precheck.py",
    "rust/ci/pr_precheck_run.py", "rust/ci/test_pr_precheck_run.py", "rust/ci/disposable_postgres.py",
    "rust/harness_support/database_guard.py", "rust/cli_harness/credential_files.py", "rust/rust-toolchain.toml",
    "rust/daemon/src/storage/schema.sql", "rust/shim/src/runtime/install.rs",
    # Nothing knows these: a new file or directory there runs everything.
    "rust/ci/new_helper.py", "rust/ci/requirements-new.txt", "rust/ci/run.sh", "rust/new.py", "rust/new.toml",
    "rust/new_tree/lib.rs", "rust/harness_support/new.py", "rust/ci/sub/test_x.py", "rust/shimmy/a.rs", "rust/daemon",
])
def test_anything_else_beside_rust_and_docs_runs_everything(extra):
    assert docs_scope.rust_docs_paths([RUST_FILE, GUIDE], True) == [GUIDE]
    assert docs_scope.rust_docs_paths([RUST_FILE, GUIDE, extra], True) == []


@pytest.mark.parametrize("path", [
    "rust/daemon/src/storage/mod.rs", "rust/shim/src/cli_help.txt", "rust/shared/src/lib.rs", "rust/Cargo.toml",
    "rust/Cargo.lock", "rust/.gitattributes", "rust/daemon/harness/w2e.py", "rust/cli_harness/rows/update.py",
    "rust/cli_harness/test_telemetry_native.py", "rust/extractor_harness/goldens/contract.linux.json",
    "rust/ci/test_stress.py", "rust/ci/ci_budget_accept/2026-12-15-a.json", "rust/producer-census.json",
    "rust/split_parity.py",
    "rust/PORTING.md", "rust/ci/notes.md", ".github/workflows/rust.yml", "CHANGELOG.md", "changelog.d/x.md",
])
def test_ordinary_rust_work_beside_a_document_takes_the_skip(path):
    assert GUIDE in docs_scope.rust_docs_paths([RUST_FILE, GUIDE, path], True)


def imported(path, tracked):
    """Tracked modules a Python file imports: by package, or beside itself."""
    folder = path.split("/")[:-1]
    for node in ast.walk(ast.parse((ROOT / path).read_text(encoding="utf-8"))):
        if isinstance(node, ast.Import):
            modules = [alias.name.split(".") for alias in node.names]
        elif isinstance(node, ast.ImportFrom):
            base = folder[:len(folder) - node.level + 1] if node.level else []
            base = [*base, *(node.module or "").split(".")] if node.module else base
            modules = [base, *([*base, alias.name] for alias in node.names)]
        else:
            continue
        for module in modules:
            for stem in ("/".join(module), "/".join([*folder, *module])):
                yield from {f"{stem}.py", f"{stem}/__init__.py"} & tracked


def suite_loads():
    """What the suite rests on under rust/: files its lanes name, files its
    helpers (every .py in tests/ but a test file) name, everything those
    import in turn, and the schema its test databases are built from."""
    from rust.harness_support import schema

    tracked = set(subprocess.check_output(["git", "ls-files", "-z", "rust", "tests"], cwd=ROOT).decode().split("\0"))
    jobs = workflow("ci.yml")["jobs"]
    lanes = json.dumps([jobs[name] for name in sorted(PYTHON_LANES)])
    lanes += (ROOT / "ops/ci_tests.sh").read_text(encoding="utf-8")
    found = {path for path in re.findall(r"rust/[\w./-]+", lanes) if path in tracked}
    helpers = [path for path in tracked if re.fullmatch(r"tests/(?!test_)[^/]+\.py", path)]
    for path in helpers:
        nodes = list(ast.walk(ast.parse((ROOT / path).read_text(encoding="utf-8"))))
        prose = {id(node.value) for node in nodes if isinstance(node, ast.Expr)}  # a docstring reads nothing
        for node in nodes:
            if isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in prose:
                found |= {name for name in re.findall(r"rust/[\w./-]+", node.value) if name in tracked}
    pending = [*helpers, *(path for path in found if path.endswith(".py"))]
    seen = set(pending)
    while pending:
        new = {path for path in imported(pending.pop(), tracked) if path.startswith("rust/")} - seen
        seen |= new
        pending.extend(new)
    storage = schema.STORAGE.relative_to(ROOT)
    named = re.findall(r"[\w.]+\.(?:sql|json)", Path(schema.__file__).read_text(encoding="utf-8"))
    found |= {f"{storage.as_posix()}/{name}" for name in named} & tracked
    return found | {path for path in seen if path.startswith("rust/")}


def test_the_skip_accepts_nothing_the_python_suite_loads():
    loads = suite_loads()
    # The derivation sees each kind: a pin, a lane's script and test, a module
    # that test imports, a fixture's module, the schema, a source a helper reads.
    assert {"rust/ci/requirements-tests.txt", "rust/ci/disposable_postgres.py", "rust/ci/test_pr_precheck_run.py",
            "rust/ci/pr_precheck_run.py", "rust/ci/pr_precheck.py", "rust/ci/parity_scope.py",
            "rust/harness_support/_windows_fixture_acl.py", "rust/cli_harness/_credential_checks.py",
            "rust/daemon/src/storage/schema.sql", "rust/daemon/src/storage/schema_plan.json",
            "rust/shim/src/runtime/install.rs"} <= loads
    taken = sorted(filter(docs_scope.rust_docs_accepts, loads))
    assert taken == [], f"the Python suite loads these: add them to docs_scope.SUITE_LOADS: {taken}"


def test_the_skip_names_no_file_the_suite_has_stopped_loading():
    tracked = subprocess.check_output(["git", "ls-files", "-z", "rust"], cwd=ROOT).decode().split("\0")
    stale = {path for path in tracked if docs_scope.SUITE_LOADS.fullmatch(path)} - suite_loads()
    assert not stale


def test_every_excluded_directory_runs_everything():
    for directory in DOCUMENT_DIRECTORY_EXCLUSIONS:
        assert docs_scope.rust_docs_paths([RUST_FILE, GUIDE, f"{directory}note.md"], True) == [], directory


@pytest.mark.parametrize("paths", [
    [], [RUST_FILE], [RUST_FILE, "rust/PORTING.md", "CHANGELOG.md", "changelog.d/x.md"],
    [GUIDE], [GUIDE, docs_scope.CENSUS], [GUIDE, min(RUST_PLAN_DOCS)], [GUIDE, ".github/workflows/rust.yml"],
])
def test_a_diff_another_rule_decides_is_not_rust_and_docs(paths):
    # Empty, Rust-only (ci.yml's step decides), documentation only (the docs
    # lane decides) and no file under rust/.
    assert docs_scope.rust_docs_paths(paths, True) == []


def test_an_irregular_file_runs_everything():
    assert docs_scope.rust_docs_paths([RUST_FILE, GUIDE], False) == []


@pytest.mark.parametrize("change", ["deleted", "renamed", "renamed-out", "symlink", "to-symlink", "gitlink"])
def test_how_a_document_changed_decides(repo, tmp_path, change):
    root, _, commit = repo
    (root / "tests").mkdir()
    (root / "tests/test_reader.py").write_text("def test_doc(): assert 'dreaming.md'\n", encoding="utf-8")
    before = commit(GUIDE)
    path = root / GUIDE
    if change == "gitlink":
        docs_scope.git("update-index", "--add", "--cacheinfo", f"160000,{before},docs/linked.md")
        docs_scope.git("commit", "-qm", "gitlink")
        docs_scope.git("commit", "-q", "--allow-empty", "-m", "next")
        (root / RUST_FILE).parent.mkdir(parents=True)
        (root / RUST_FILE).write_text("x", encoding="utf-8")
        docs_scope.git("add", RUST_FILE)
        docs_scope.git("commit", "-qm", "rust")
        docs_scope.git("reset", "-q", "--soft", before)
        docs_scope.git("commit", "-qm", "batch")
        sha = docs_scope.git("rev-parse", "HEAD").strip()
    else:
        if change == "deleted":
            path.unlink()
        elif change == "renamed":
            path.rename(path.with_name("dreams.md"))
        elif change == "renamed-out":
            path.rename(root / "helper.py")
        elif change == "symlink":
            (root / "docs/linked.md").symlink_to("guide/dreaming.md")
        else:
            path.unlink()
            path.symlink_to("../../initial.txt")
        sha = commit(RUST_FILE)
    ci, _ = ci_outputs(root, tmp_path, batch_env(sha), before)
    if change in ("deleted", "renamed"):
        # Both sides are documents, and the old name's readers run.
        assert ci == {"python": "false", "rust_docs": "true"}
        assert "tests/test_reader.py::test_doc" in docs_scope.rust_docs_selection(batch_env(sha))[1]
    else:
        assert ci == {"python": "true"}


@pytest.mark.parametrize("fail", ["diff", "selection", "syntax", "empty", "wrong-sha", "no-sha"])
def test_a_batch_it_cannot_judge_runs_everything(repo, tmp_path, monkeypatch, fail):
    root, before, commit = repo
    sha = commit(RUST_FILE, GUIDE)
    env = batch_env(sha)
    assert docs_scope.rust_docs_selection(env)[0]

    def broken(*args):
        raise {"diff": ValueError, "selection": subprocess.SubprocessError, "syntax": SyntaxError}[fail]("broken")

    if fail == "diff":
        monkeypatch.setattr(docs_scope, "changed_paths", broken)
    elif fail in ("selection", "syntax"):
        monkeypatch.setattr(docs_scope, "doc_tests", broken)
    elif fail == "empty":
        docs_scope.git("commit", "-q", "--allow-empty", "-m", "nothing")
        env = batch_env(docs_scope.git("rev-parse", "HEAD").strip())
        before = sha
    elif fail == "wrong-sha":
        env = batch_env(before)
    else:
        del env["GITHUB_SHA"]
    assert docs_scope.rust_docs_selection(env) == (False, [])
    ci, _ = ci_outputs(root, tmp_path, env, before)
    assert ci == {"python": "true"}
    assert selected_lanes("ci.yml", CI_JOBS, "pull_request", ci) == {*PYTHON_LANES, "frontend"}


def test_a_crashed_documentation_step_runs_everything():
    # continue-on-error leaves its outputs empty; only "Classify the change" speaks.
    job = workflow("ci.yml")["jobs"]["scope"]
    assert next(step for step in job["steps"] if step.get("id") == "docs")["continue-on-error"] is True

    class Crashed(ScopeOutputs):
        def lookup(self, path):
            return {"scope": {"python": "true"}}.get(path[1], {}).get(path[3], "") if path[0] == "steps" else (
                super().lookup(path))

    outputs = {name: Crashed("pull_request", {}).run(condition_text(job["outputs"][name]))
               for name in ("python", "rust_only", "docs", "rust_docs")}
    assert outputs["python"] == "true" and not any(outputs[name] for name in ("rust_only", "docs", "rust_docs"))


@pytest.mark.parametrize("head_ref", ["docs/example", "Integrate/x", "integrated/x", ""])
def test_only_a_batch_branch_takes_the_rust_and_docs_verdict(repo, head_ref):
    _, _, commit = repo
    sha = commit(RUST_FILE, GUIDE)
    assert docs_scope.rust_docs_selection(batch_env(sha, head_ref)) == (False, [])


@pytest.mark.parametrize("event", ["schedule", "workflow_dispatch", "merge_group"])
def test_no_other_event_takes_the_rust_and_docs_verdict(repo, event):
    _, _, commit = repo
    sha = commit(RUST_FILE, GUIDE)
    assert docs_scope.rust_docs_selection({**batch_env(sha), "EVENT_NAME": event}) == (False, [])


@pytest.mark.parametrize("case", ["proved", "readers-skipped", "readers-failed", "guards-failed", "other-tree",
                                  "direct", "api-failure", "no-token", "forced", "with-script", "stale-before"])
def test_a_push_skips_the_lanes_only_when_its_batch_ran_all_three_steps(repo, tmp_path, monkeypatch, case):
    root, before, commit = repo
    sha = commit(RUST_FILE, GUIDE, *(["ops/tool.py"] if case == "with-script" else []))
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"ref": MASTER, "after": sha, "forced": case == "forced",
                                 "before": "2" * 40 if case == "stale-before" else before}), encoding="utf-8")
    env = {"EVENT_NAME": "push", "HEAD_REF": "", "GITHUB_EVENT_NAME": "push", "GITHUB_REF": MASTER,
           "GITHUB_SHA": sha, "GITHUB_EVENT_PATH": str(event), "GITHUB_TOKEN": "fixture",
           "GITHUB_API_URL": "https://api.example.com", "GITHUB_REPOSITORY": "example/repo"}
    if case == "no-token":
        del env["GITHUB_TOKEN"]
    head = "a" * 40
    repository = {"full_name": "example/repo"}
    conclusions = {"readers-skipped": "skipped", "readers-failed": "failure"}
    steps = [{"name": name, "conclusion": conclusions.get(case, "success")
              if name == "Documentation guards and readers" else "success"} for name in docs_scope.GUARDS_STEPS]

    def get(path):
        if case == "api-failure":
            raise ci_batch_passed.ApiError("HTTP 503")
        if path.endswith("/pulls"):
            return [] if case == "direct" else [{
                "number": 1, "base": {"ref": "master"}, "merged_at": "2026-12-22T00:00:00Z",
                "merge_commit_sha": sha, "head": {"ref": "integrate/fixture", "sha": head, "repo": repository}}]
        if "/git/commits/" in path:
            return {"tree": {"sha": "other" if case == "other-tree" and path.endswith(head) else "same"}}
        if "/actions/workflows/ci.yml/runs?" in path:
            return {"workflow_runs": [{"path": ".github/workflows/ci.yml", "event": "pull_request", "id": 1,
                                       "head_sha": head, "head_branch": "integrate/fixture", "run_attempt": 1,
                                       "head_repository": repository, "status": "completed"}]}
        return {"total_count": 1, "jobs": [{
            "name": "guards", "head_sha": head, "status": "completed", "steps": steps,
            "conclusion": "failure" if case == "guards-failed" else "success"}]}

    monkeypatch.setattr(docs_scope, "github_get", lambda token, url: get)
    ci, _ = ci_outputs(root, tmp_path, env, before)
    if case != "proved":
        assert ci == {"python": "true"}
        assert selected_lanes("ci.yml", CI_JOBS, "push", ci) == {*PYTHON_LANES, "frontend"}
        return
    assert ci == {"python": "false", "rust_docs": "true"}
    assert selected_lanes("ci.yml", CI_JOBS, "push", ci) == {"guards", "frontend"}
    # Without the batch step's own answer every guards step runs again, with a
    # selection to run; with it they skip and the job still succeeds.
    assert guards_steps(ci) == ALL_GUARDS
    assert set(docs_scope.DOC_GUARDS) <= set(docs_scope.rust_docs_selection(env)[1])
    assert guards_steps({**ci, "batch_passed": '["guards"]'}) == set()

    # The next nightly never reuses that push: its guards succeeded.
    def nightly(path):
        if "/runs?" in path:
            return {"workflow_runs": [{"path": ".github/workflows/ci.yml", "event": "push", "head_sha": sha,
                                       "head_branch": "master", "head_repository": repository, "id": 2,
                                       "status": "completed", "conclusion": "success"}]}
        return {"jobs": [{"name": "guards", "conclusion": "success"}, {"name": "test", "conclusion": "skipped"}]}

    step = next(step for step in workflow("ci.yml")["jobs"]["scope"]["steps"] if step.get("id") == "push")
    words = shlex.split(step["run"])
    reused, why = ci_push_passed.decide(
        nightly, repo="example/repo", event="schedule", ref=MASTER, sha=sha, workflow=".github/workflows/ci.yml",
        not_if_passed=(words[words.index("--not-if-job-passed") + 1],))
    assert not reused and "skipped lanes this nightly runs" in why


def run_docs_step(monkeypatch, tests, **env):
    """The pytest targets `docs_scope tests` runs for this selection."""
    ran = []
    monkeypatch.setattr(sys, "argv", ["docs_scope", "tests"])
    monkeypatch.setenv("DOC_TESTS", json.dumps(tests))
    monkeypatch.delenv("RUST_DOCS", raising=False)
    for name, value in env.items():
        monkeypatch.setenv(name, value)
    monkeypatch.setattr(subprocess, "call", lambda argv, *, cwd: ran.extend(argv[4:]) or 0)
    monkeypatch.setattr(docs_scope, "fetch_frozen_sources", lambda root: None)
    with pytest.raises(SystemExit) as result:
        docs_scope.main()
    assert result.value.code == 0
    return ran


def test_guards_runs_every_selected_document_test_once(monkeypatch):
    # The real selection for the guides on this tree, split over the job's steps.
    tests = docs_scope.doc_tests([GUIDE, "docs/guide/configuration.md", "README.md", "llms-full.txt"])
    ran = run_docs_step(monkeypatch, tests, RUST_DOCS="true")
    steps = {step.get("name"): step.get("run", "").split() for step in workflow("ci.yml")["jobs"]["guards"]["steps"]}
    others = {*steps["Tree-wide guards"], *steps["Live tests that read rust/ files"]}
    left_out = set(tests) - set(ran)
    assert "tests/test_integrate_script.py" in left_out and "tests/test_llms_txt.py" in ran
    # Left out only for the whole file, never for one of its tests alone.
    assert {test.split("::")[0] for test in left_out} <= others
    assert not {test.split("::")[0] for test in ran} & others
    # A documentation-only change runs this step alone, so it keeps them all.
    assert run_docs_step(monkeypatch, tests) == run_docs_step(monkeypatch, tests, RUST_DOCS="") == tests


def test_a_step_that_narrows_its_files_leaves_nothing_out_quietly(tmp_path, monkeypatch):
    text = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    path = tmp_path / ".github/workflows/ci.yml"
    path.parent.mkdir(parents=True)
    path.write_text(text.replace("python -m pytest -q -n 2 --dist loadfile\n", "python -m pytest -q -k board\n"),
                    encoding="utf-8")
    monkeypatch.setattr(docs_scope, "ROOT", tmp_path)
    with pytest.raises(ValueError, match="runs whole"):
        docs_scope.run_beside(["tests/test_llms_txt.py"])


def test_the_named_steps_are_the_guards_jobs_own():
    names = [step.get("name") for step in workflow("ci.yml")["jobs"]["guards"]["steps"]]
    assert all(names.count(name) == 1 for name in docs_scope.GUARDS_STEPS)


@pytest.mark.parametrize("workflow_name, rust_docs", [("ci", "true"), ("rust", None)])
def test_the_command_writes_the_rust_and_docs_verdict_for_ci_alone(repo, tmp_path, monkeypatch, workflow_name,
                                                                   rust_docs):
    _, _, commit = repo
    sha = commit(RUST_FILE, GUIDE)
    output = tmp_path / "output"
    for name, value in {**batch_env(sha), "GITHUB_OUTPUT": str(output)}.items():
        monkeypatch.setenv(name, value)
    monkeypatch.delenv("GITHUB_EVENT_NAME", raising=False)
    monkeypatch.setattr(sys, "argv", ["docs_scope", workflow_name])
    docs_scope.main()
    values = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
    assert values.get("rust_docs") == rust_docs
    if rust_docs:
        assert values["decision"] == "other" and set(docs_scope.DOC_GUARDS) <= set(json.loads(values["docs_tests"]))
    else:
        assert values == {"full": "true", "rust": "true", "docs": "false"}
