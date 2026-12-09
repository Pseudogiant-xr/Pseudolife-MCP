"""Release gates for version checks, native assets and protected publication.

Since 0.27.0, the last wheel, a release publishes no wheel and no MCP Registry
entry. The `approve` job, on the protected `release` environment, is the one
human approval: it comes after the native archives are attached and before any
image or the readiness marker publishes."""
from fnmatch import fnmatchcase
from graphlib import TopologicalSorter
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest
import yaml

from rust.ci.ci_budget import can_start, needs_of


NATIVE_BUILD_JOBS = {"rust-assets", "rust-assets-bundle"}
NATIVE_ASSET_JOBS = NATIVE_BUILD_JOBS | {"rust-assets-publish"}
PROTECTED_PUBLISHERS = {"approve", "images", "rust-image", "release-ready"}
# The jobs the Python package needed; none may come back.
RETIRED_JOBS = {"build", "publish", "registry"}

EXPECTED_GATES = {
    **{
        name: "github.event_name == 'release'"
        for name in ("guards", "approve", "images", "rust-image")
    },
    "rust-assets": "!cancelled() && (github.event_name == 'workflow_dispatch' || (github.event_name == 'release' && needs.guards.result == 'success'))",
    "rust-assets-bundle": "!cancelled() && needs.rust-assets.result == 'success'",
    "rust-assets-publish": "!cancelled() && github.event_name == 'release' && needs.guards.result == 'success' && needs.rust-assets-bundle.result == 'success'",
    "release-ready": (
        "!cancelled() && github.event_name == 'release' "
        "&& needs.rust-assets-publish.result == 'success' && needs.approve.result == 'success' "
        "&& needs.images.result == 'success' && needs.rust-image.result == 'success'"
    ),
}


@pytest.fixture
def workflow():
    root = Path(__file__).resolve().parents[1]
    return yaml.safe_load((root / ".github/workflows/release.yml").read_text(encoding="utf-8"))


@pytest.fixture
def jobs(workflow):
    return workflow["jobs"]


def assert_release_gates(jobs):
    for name, expected in EXPECTED_GATES.items():
        expression = jobs[name]["if"].strip().removeprefix("${{").removesuffix("}}").strip()
        assert " ".join(expression.split()) == expected, name


@pytest.mark.parametrize("name", EXPECTED_GATES)
def test_release_gate_rejects_added_dispatch_bypass(name):
    jobs = {key: {"if": value} for key, value in EXPECTED_GATES.items()}
    jobs[name]["if"] += " || github.event_name == 'workflow_dispatch'"
    with pytest.raises(AssertionError, match=name):
        assert_release_gates(jobs)


def test_rust_release_image_builds_the_rust_daemon(jobs):
    job = jobs["rust-image"]
    assert job["needs"] == "approve"
    assert job["permissions"] == {"contents": "read", "packages": "write"}
    build = next(s for s in job["steps"] if s.get("uses", "").startswith("docker/build-push-action@"))
    assert build["with"]["file"] == "ops/Dockerfile.daemon-rust"
    assert build["with"]["push"] is True
    assert build["with"]["tags"].splitlines() == [
        "ghcr.io/${{ env.OWNER_LC }}/pseudolife-daemon-rust:${{ env.VERSION }}"]
    assert "BUILD_SOURCE=release" in build["with"]["build-args"]


def test_privileged_jobs_only_run_on_release_event(workflow, jobs):
    assert workflow["permissions"] == {"contents": "read"}
    # PyYAML also accepts the YAML 1.1 boolean spelling `on`.
    assert workflow.get("on", workflow.get(True))["release"] == {"types": ["published"]}
    privileged = set()
    for name, job in jobs.items():
        permissions = job.get("permissions", workflow["permissions"])
        has_write = permissions == "write-all" or (
            isinstance(permissions, dict) and "write" in permissions.values()
        )
        if has_write or "environment" in job:
            privileged.add(name)
            assert not can_start(job, set(), "workflow_dispatch"), name
    assert privileged == PROTECTED_PUBLISHERS | {"rust-assets-publish"}
    assert_release_gates(jobs)


def _reachable_jobs(jobs, event, unsuccessful=()):
    """Find jobs that can start given prerequisites that did not succeed.

    The budget evaluator treats those results as skipped. For the conditions
    pinned here, failed and skipped prerequisites both block success checks.
    """
    blocked = set(unsuccessful)
    graph = {name: needs_of(job) for name, job in jobs.items()}
    for name in TopologicalSorter(graph).static_order():
        if not can_start(jobs[name], blocked, event):
            blocked.add(name)
    return jobs.keys() - blocked


def test_dispatch_cannot_reach_any_publisher(jobs):
    assert _reachable_jobs(jobs, "workflow_dispatch") == NATIVE_BUILD_JOBS
    for name in NATIVE_BUILD_JOBS:
        assert jobs[name]["permissions"] == {"contents": "read"}


def test_bundle_rerun_downloads_only_target_archives(jobs):
    uploaded = next(step["with"]["name"] for step in jobs["rust-assets"]["steps"]
                    if step.get("uses", "").startswith("actions/upload-artifact@"))
    pattern = next(step["with"]["pattern"] for step in jobs["rust-assets-bundle"]["steps"]
                   if step.get("uses", "").startswith("actions/download-artifact@"))
    complete = next(step["with"]["name"] for step in jobs["rust-assets-bundle"]["steps"]
                    if step.get("uses", "").startswith("actions/upload-artifact@"))
    for row in jobs["rust-assets"]["strategy"]["matrix"]["include"]:
        assert fnmatchcase(uploaded.replace("${{ matrix.target }}", row["target"]), pattern)
    assert not fnmatchcase(complete, pattern), "reruns must not ingest the previous complete bundle"


def test_version_guards_gate_the_native_build(jobs):
    guards = jobs["guards"]
    assert guards["permissions"] == {"contents": "read"}
    # No server.json or pyproject.toml check: both stay at the last wheel's
    # version, and either check would refuse every later tag.
    assert [step["name"] for step in guards["steps"] if "run" in step] == [
        "Guard — release tag must match the release version",
        "Guard — native crate versions must match the release",
    ]
    assert guards["steps"][-2]["run"] == 'python rust/ci/release_version.py check --tag "$GITHUB_REF_NAME"'
    assert guards["steps"][-1]["run"] == "python rust/ci/release_assets.py version"
    assert not any(step.get("uses", "").startswith("actions/upload-artifact@") for step in guards["steps"])
    for name in NATIVE_ASSET_JOBS | PROTECTED_PUBLISHERS:
        assert "guards" in _upstream(jobs, name), name
    assert _reachable_jobs(jobs, "release", {"guards"}) == set()


def test_asset_upload_verifies_downloads_and_supports_partial_retry(jobs):
    steps = jobs["rust-assets-publish"]["steps"]
    download = next(i for i, step in enumerate(steps) if step.get("uses", "").startswith("actions/download-artifact@"))
    verify = next(i for i, step in enumerate(steps) if step.get("run", "").strip() == "sha256sum --check SHA256SUMS")
    upload = next(i for i, step in enumerate(steps)
                  if step.get("run", "").strip() == "python rust/ci/release_assets.py publish")
    assert download < verify < upload
    assert steps[verify]["working-directory"] == "release-assets"
    assert any(step.get("uses", "").startswith("actions/checkout@") for step in steps[:upload])
    assert any(step.get("uses", "").startswith("actions/setup-python@") for step in steps[:upload])


def _upstream(jobs, name) -> set[str]:
    """Every job `name` waits for, directly or through another job."""
    seen, todo = set(), needs_of(jobs[name])
    while todo:
        job = todo.pop()
        if job not in seen:
            seen.add(job)
            todo.extend(needs_of(jobs[job]))
    return seen


def assert_ready_job_dependencies(jobs):
    assert sorted(needs_of(jobs["release-ready"])) == [
        "approve", "images", "rust-assets-publish", "rust-image"]


def test_release_ready_depends_on_the_approval_the_archives_and_the_images(jobs):
    assert_ready_job_dependencies(jobs)
    ready = jobs["release-ready"]
    assert ready["permissions"] == {"contents": "write"}
    assert jobs["images"]["outputs"] == {"pg-digest": "${{ steps.pg.outputs.digest }}"}
    assert jobs["rust-image"]["outputs"] == {"digest": "${{ steps.daemon.outputs.digest }}"}
    for name, step_ids in (("images", {"pg"}), ("rust-image", {"daemon"})):
        builds = [s for s in jobs[name]["steps"] if s.get("uses", "").startswith("docker/build-push-action@")]
        assert {s["id"] for s in builds} == step_ids
        # The PostgreSQL image is pushed by digest and tagged only after its
        # collation check (test_the_pg_image_is_tagged_only_after_its_collation_check).
        by_digest = {"pg"}
        assert all(s["with"].get("push") is True if s["id"] not in by_digest else
                   s["with"].get("outputs") == "type=image,push-by-digest=true,name-canonical=true,push=true"
                   and "push" not in s["with"]
                   for s in builds)
        assert "continue-on-error" not in jobs[name]
        assert not any("continue-on-error" in s for s in jobs[name]["steps"])
    steps = [s for s in ready["steps"] if s.get("run") == "python rust/ci/release_assets.py publish-ready"]
    assert len(steps) == 1
    assert steps[0]["env"] == {
        "GH_TOKEN": "${{ github.token }}",
        "PG_IMAGE_DIGEST": "${{ needs.images.outputs.pg-digest }}",
        "RUST_IMAGE_DIGEST": "${{ needs.rust-image.outputs.digest }}",
    }


def test_the_pg_image_is_tagged_only_after_its_collation_check(jobs):
    """Every update moves hosts' PostgreSQL to the release's image (issue
    #2224), so the image gets a release's tags only after
    rust/ci/pg_image_identity.py has checked it, and the previous release's,
    against the banks' collation libraries; a refused image is pushed under
    no tag."""
    steps = jobs["images"]["steps"]
    names = [s.get("name", "") for s in steps]
    build = next(i for i, s in enumerate(steps) if s.get("id") == "pg")
    assert "tags" not in steps[build]["with"] or ":" not in steps[build]["with"]["tags"]
    assert "push" not in steps[build]["with"]
    assert steps[build]["with"]["outputs"] == "type=image,push-by-digest=true,name-canonical=true,push=true"
    check = next(i for i, s in enumerate(steps) if "pg_image_identity.py check" in s.get("run", ""))
    tag = next(i for i, s in enumerate(steps) if "imagetools create" in s.get("run", ""))
    assert build < check < tag, names
    run = steps[check]["run"]
    assert '"$candidate" "$previous"' in run and "pseudolife-pg@${DIGEST}" in run
    assert 'previous="ghcr.io/${OWNER_LC}/pseudolife-pg:18"' in run
    assert steps[check]["env"]["DIGEST"] == steps[tag]["env"]["DIGEST"] == "${{ steps.pg.outputs.digest }}"
    assert 'pseudolife-pg:18-${VERSION}' in steps[tag]["run"] and 'pseudolife-pg@${DIGEST}' in steps[tag]["run"]
    # Then both tags are read back and must name the checked digest.
    verify = next(i for i, s in enumerate(steps) if "imagetools inspect" in s.get("run", ""))
    assert tag < verify, names
    assert steps[verify]["env"]["DIGEST"] == "${{ steps.pg.outputs.digest }}"
    assert 'for tag in 18 "18-${VERSION}"' in steps[verify]["run"]
    assert '"$found" != "$DIGEST"' in steps[verify]["run"] and "exit 1" in steps[verify]["run"]
    assert not any(s.get("continue-on-error") for s in steps)


def test_releases_publish_no_python_daemon_image(jobs):
    # The Python daemon is retired: from 0.26.0 no release builds or pushes
    # its image. The Rust daemon and PostgreSQL images stay.
    pushed = []
    for name, job in jobs.items():
        for step in job.get("steps", []):
            if step.get("uses", "").startswith("docker/build-push-action@"):
                assert step["with"]["file"] != "ops/Dockerfile.daemon", name
                pushed += [line.strip() for line in step["with"]["tags"].splitlines() if line.strip()]
    assert pushed, "no image build found"
    repositories = {tag.rsplit(":", 1)[0].rsplit("/", 1)[-1] for tag in pushed}
    assert repositories == {"pseudolife-pg", "pseudolife-daemon-rust"}


def test_release_ready_dependency_guard_rejects_early_publication():
    for needs in (["images", "rust-image"], ["approve", "images", "rust-image"]):
        with pytest.raises(AssertionError):
            assert_ready_job_dependencies({"release-ready": {"needs": needs}})


def test_release_ready_does_not_run_when_the_rust_image_is_skipped(jobs):
    reachable = _reachable_jobs(jobs, "release", {"rust-image"})
    assert reachable == jobs.keys() - {"rust-image", "release-ready"}


def _environment_name(job):
    environment = job.get("environment")
    return environment.get("name") if isinstance(environment, dict) else environment


def test_publishers_wait_for_the_human_approval_gate(jobs):
    # The protected `release` environment (required reviewers) holds the one
    # approval. The `pypi` environment stays in the repository settings for a
    # possible bridge wheel, but no job names it.
    assert {name for name, job in jobs.items() if "environment" in job} == {"approve"}
    assert _environment_name(jobs["approve"]) == "release"
    for name in PROTECTED_PUBLISHERS - {"approve"}:
        assert "approve" in needs_of(jobs[name]), name
    assert not PROTECTED_PUBLISHERS & _reachable_jobs(jobs, "release", {"approve"})


def test_the_approval_job_publishes_nothing_itself(jobs):
    # It only holds the approval: a read-only token for its environment
    # check, no secret, no action.
    approve = jobs["approve"]
    assert approve["permissions"] == {"actions": "read"}
    assert approve["steps"], "a job needs at least one step"
    for step in approve["steps"]:
        assert "uses" not in step, step
        assert "secrets." not in str(step), step


GATE_CHECK = "Refuse a run nobody approved"


def _gate_check(jobs):
    step = jobs["approve"]["steps"][0]
    assert step["name"] == GATE_CHECK, "the approval check must run before anything else"
    return step


def test_the_approval_job_first_refuses_a_run_nobody_approved(jobs):
    # GitHub creates a missing environment unprotected the first time a run
    # names it; the job would then run with no approval at all. The signal is
    # this run's review history, not the environment's current settings.
    step = _gate_check(jobs)
    assert step["env"] == {"GH_TOKEN": "${{ github.token }}"}
    assert 'gh api "repos/${GITHUB_REPOSITORY}/actions/runs/${GITHUB_RUN_ID}/approvals"' in step["run"]
    assert "environments/release" not in step["run"], "configured reviewers alone approve nothing"


def _approval(state, *environments):
    return {"state": state, "environments": [{"name": name} for name in environments],
            "user": {"login": "reviewer"}, "comment": ""}


@pytest.mark.skipif(sys.platform == "win32" or not shutil.which("jq") or not shutil.which("bash"),
                    reason="runs the step's own bash with a stub gh and the real jq")
@pytest.mark.parametrize("approvals, status, ok", [
    ([_approval("approved", "release")], 0, True),
    ([_approval("rejected", "release"), _approval("approved", "release")], 0, True),
    ([], 0, False),
    ([_approval("rejected", "release")], 0, False),
    ([_approval("approved", "pypi")], 0, False),
    ([_approval("approved")], 0, False),
    ([_approval("approved", "pypi", "release")], 0, True),
    # GitHub treats environment names case-insensitively.
    ([_approval("approved", "Release")], 0, True),
    ([_approval("pending", "release")], 0, False),
    ([_approval("approved", "release")], 1, False),
    # Output the count filter never prints today, as a later edit or gh
    # change could: anything but a positive count must fail.
    ("", 0, False),
    ("x", 0, False),
    ("null", 0, False),
], ids=["approved", "approved-after-a-rejection", "no-approval-reviewers-alone", "rejected",
        "other-environment", "no-environment", "approved-with-another-environment",
        "approved-other-case", "pending",
        "api-error", "empty-output", "non-numeric-output", "null-output"])
def test_the_approval_check_fails_closed(jobs, tmp_path, approvals, status, ok):
    fixture = tmp_path / "approvals.json"
    if isinstance(approvals, str):
        # The stub prints this text as the filter's output.
        emit = f"printf '%s\\n' '{approvals}'"
    else:
        fixture.write_text(json.dumps(approvals), encoding="utf-8")
        emit = f'exec jq -r "$4" "{fixture}"'
    stub = tmp_path / "bin" / "gh"
    stub.parent.mkdir()
    # gh api <path> --jq <expr>: print the filtered fixture, as gh does, or fail.
    stub.write_text(f"""#!/usr/bin/env bash
[ "$1 $2" = "api repos/owner/repo/actions/runs/42/approvals" ] && [ "$3" = "--jq" ] || exit 64
[ {status} = 0 ] || {{ echo "gh: HTTP 403" >&2; exit 1; }}
{emit}
""", encoding="utf-8")
    stub.chmod(0o755)
    env = {"PATH": f"{stub.parent}{os.pathsep}{os.environ['PATH']}",
           "GITHUB_REPOSITORY": "owner/repo", "GITHUB_RUN_ID": "42", "GH_TOKEN": "unused"}
    # The runner's default shell for `run:` steps.
    result = subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c",
                             _gate_check(jobs)["run"]], env=env, capture_output=True, text=True)
    assert (result.returncode == 0) is ok, result
    if not ok and status == 0:
        assert "nobody approved the release environment for this run" in result.stderr


def test_native_archives_reach_the_release_before_approval(jobs):
    # The maintainer approves a release whose archives and SHA256SUMS are
    # already attached, so the marker never announces a release without them.
    assert needs_of(jobs["approve"]) == ["rust-assets-publish"]
    for name in NATIVE_ASSET_JOBS:
        assert not PROTECTED_PUBLISHERS & _upstream(jobs, name), name
        assert not PROTECTED_PUBLISHERS & _reachable_jobs(jobs, "release", {name}), name
    # A job or step that masks failure could let incomplete builds publish.
    for name in NATIVE_ASSET_JOBS | {"guards", "approve"}:
        assert "continue-on-error" not in jobs[name], name
        assert not any("continue-on-error" in step for step in jobs[name]["steps"]), name


def test_releases_publish_no_wheel_and_no_registry_entry(jobs):
    # 0.27.0 was the last wheel; the PyPI and MCP Registry listings stay frozen.
    assert not RETIRED_JOBS & jobs.keys()
    for name, job in jobs.items():
        text = str(job)
        for retired in ("pypa/gh-action-pypi-publish", "mcp-publisher", "python -m build",
                        "twine", "server.json", "pyproject.toml"):
            assert retired not in text, (name, retired)


def test_no_workflow_names_the_pypi_environment():
    root = Path(__file__).resolve().parents[1]
    for path in sorted((root / ".github/workflows").glob("*.y*ml")):
        workflow = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
        for name, job in (workflow.get("jobs") or {}).items():
            assert _environment_name(job) != "pypi", (path.name, name)


def test_no_release_job_is_gated_by_a_repository_variable(jobs):
    # An unset repository variable skips its job without failing the run, and a
    # skipped rust-image leaves RELEASE-READY.json absent: native clients would
    # then never learn of a release that GHCR already serves.
    for name, job in jobs.items():
        assert "vars." not in str(job.get("if", "")), name
