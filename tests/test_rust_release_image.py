"""Release gates for version checks, native assets and protected publication.

Since 0.27.0, the last wheel, a release publishes no wheel and no MCP Registry
entry. The `approve` job, on the protected `release` environment, is the one
human approval: it comes after the native archives are attached and the Rust
image is built, and before any image or the readiness marker publishes."""
from copy import deepcopy
from fnmatch import fnmatchcase
from graphlib import TopologicalSorter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

import pytest
import yaml

from rust.ci import macos_binary, release_assets, release_image
from rust.ci.ci_budget import can_start, needs_of


NATIVE_BUILD_JOBS = {"rust-assets", "rust-assets-intel-mac", "rust-assets-bundle"}
NATIVE_ASSET_JOBS = NATIVE_BUILD_JOBS | {"rust-assets-publish"}
# Built before the approval into a workflow artifact, published after it.
IMAGE_BUILD_JOB = "rust-image-build"
DAEMON_BUILDS = {IMAGE_BUILD_JOB, "rust-image-build-arm64"}
PG_BUILDS = {"pg-image-build", "pg-image-build-arm64"}
PG_DISPATCH = {"pg-dispatch", "pg-dispatch-arm64"}
DISPATCH_JOBS = NATIVE_BUILD_JOBS | DAEMON_BUILDS | PG_DISPATCH | {"check-indexes", "export-bank", "restore-bank"}
PROTECTED_PUBLISHERS = {"approve", "images", "rust-image", "release-ready"}
# The jobs the Python package needed; none may come back.
RETIRED_JOBS = {"build", "publish", "registry"}

EXPECTED_GATES = {
    **{
        name: "github.event_name == 'release'"
        for name in ("guards", "approve", "images", "rust-image", *PG_BUILDS)
    },
    **{
        name: "!cancelled() && (github.event_name == 'workflow_dispatch' || (github.event_name == 'release' && needs.guards.result == 'success'))"
        for name in ("rust-assets", *DAEMON_BUILDS)
    },
    **{name: "github.event_name == 'workflow_dispatch'" for name in PG_DISPATCH},
    "rust-assets-intel-mac": "!cancelled() && needs.rust-assets.result == 'success'",
    "rust-assets-bundle": "!cancelled() && needs.rust-assets.result == 'success'",
    "rust-assets-publish": "!cancelled() && github.event_name == 'release' && needs.guards.result == 'success' && needs.rust-assets-bundle.result == 'success' && needs.rust-assets-intel-mac.result == 'success'",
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


# Sorted: parallel workers must collect the same order, and the sets above have none.
@pytest.mark.parametrize("name", sorted(EXPECTED_GATES))
def test_release_gate_rejects_added_dispatch_bypass(name):
    jobs = {key: {"if": value} for key, value in EXPECTED_GATES.items()}
    jobs[name]["if"] += " || github.event_name == 'workflow_dispatch'"
    with pytest.raises(AssertionError, match=name):
        assert_release_gates(jobs)


def _step(job, name):
    return next(step for step in job["steps"] if step.get("name") == name)


def assert_the_image_build_cannot_publish(job):
    """Before the approval the image may exist only inside this run."""
    assert job["permissions"] == {"contents": "read"}
    text = str(job)
    # The registry is named once, for the provenance attestation's subject.
    assert text.count("ghcr.io") == 1
    assert ('echo "IMAGE=ghcr.io/${OWNER_LC}/pseudolife-daemon-rust:${VERSION}"'
            in _step(job, "Record the image name and build time")["run"])
    for forbidden in ("secrets.", "github.token", "docker/login-action", "docker://",
                      "docker push", "imagetools create", "release_image.py push", "push=true"):
        assert forbidden not in text, forbidden
    build = _step(job, "Build the Rust daemon image into an archive")["with"]
    assert build["outputs"] == "type=oci,dest=${{ env.ARCHIVE }},name=${{ env.IMAGE }}"
    assert not {"push", "load", "tags", "cache-to"} & build.keys()


def test_the_rust_image_is_built_before_the_approval_and_not_published(jobs):
    job = jobs[IMAGE_BUILD_JOB]
    assert needs_of(job) == ["guards"]
    assert_the_image_build_cannot_publish(job)
    build = _step(job, "Build the Rust daemon image into an archive")
    assert build["id"] == "image"
    assert build["with"]["file"] == "ops/Dockerfile.daemon-rust"
    assert build["with"]["platforms"] == "linux/${{ env.ARCH }}"
    assert build["with"]["build-args"].splitlines() == [
        "GIT_SHA=${{ github.sha }}", "GIT_DIRTY=false", "BUILD_TIME=${{ env.BUILD_TIME }}", "BUILD_SOURCE=release"]
    assert job["outputs"] == {"digest": "${{ steps.image.outputs.digest }}"}
    # The maintainer is asked once the image exists, so a build that fails
    # stops the release before the approval.
    assert IMAGE_BUILD_JOB in needs_of(jobs["approve"])


@pytest.mark.parametrize("change", [
    lambda job: job["permissions"].update(packages="write"),
    lambda job: _step(job, "Build the Rust daemon image into an archive")["with"].update(push=True),
    lambda job: _step(job, "Build the Rust daemon image into an archive")["with"].update(
        outputs="type=image,push-by-digest=true,name-canonical=true,push=true"),
    lambda job: job["steps"].append({"uses": "docker/login-action@v3", "with": {"registry": "ghcr.io"}}),
], ids=["package-permission", "push", "push-by-digest", "registry-login"])
def test_an_image_build_that_could_publish_early_is_refused(jobs, change):
    job = deepcopy(jobs[IMAGE_BUILD_JOB])
    assert_the_image_build_cannot_publish(job)
    change(job)
    with pytest.raises(AssertionError):
        assert_the_image_build_cannot_publish(job)


@pytest.mark.parametrize("job,kind", [("rust-image", "rust"), ("images", "pg")])
def test_the_approved_image_is_the_archives_that_were_built(jobs, job, kind):
    publish = jobs[job]
    build = kind + "-image-build"
    assert set(needs_of(publish)) == {"approve", build, build + "-arm64"}
    assert publish["permissions"] == {"contents": "read", "packages": "write"}
    download = _action(publish, "actions/download-artifact")["with"]
    assert download["path"] == "${{ runner.temp }}/images" and download["merge-multiple"]
    push = publish["steps"][-1]
    assert push["id"] == "publish" and "release_image.py push" in push["run"]
    for suffix, arch, var in [("", "amd64", "AMD_DIGEST"), ("-arm64", "arm64", "ARM_DIGEST")]:
        native = jobs[build + suffix]
        upload = _action(native, "actions/upload-artifact")["with"]
        assert upload["name"] == "${{ env.ARTIFACT }}" and upload["path"] == "${{ env.ARCHIVE }}"
        assert upload["if-no-files-found"] == "error" and upload["overwrite"]
        assert fnmatchcase(native["env"]["ARTIFACT"], download["pattern"])
        assert native["env"]["ARCH"] == arch
        assert native["env"]["ARCHIVE"] == f"{kind}-{arch}.tar"
        assert publish["env"][var] == "${{ needs." + build + suffix + ".outputs.digest }}"
        flag = "--arm-" if suffix else "--"
        assert f'{flag}archive "$RUNNER_TEMP/images/{kind}-{arch}.tar" {flag}digest "${var}"' in push["run"]
        check = _step(native, "Check the archive holds the image the build reported")
        assert check["run"] == ('python3 rust/ci/release_image.py check --archive "$ARCHIVE" '
                                '--digest "$DIGEST" --image "$IMAGE" --arch "$ARCH"')
        assert check["env"] == {"DIGEST": "${{ steps.image.outputs.digest }}"}
    assert not any(s.get("uses", "").startswith("docker/build-push-action@") for s in publish["steps"])


def buildkit_problems(workflow, form):
    """Why a release image may be built by another BuildKit than `form`, the
    one rust/ci/release_image.py's provenance form was read from."""
    image = str((workflow.get("env") or {}).get("BUILDKIT_IMAGE"))
    problems = []
    if not re.fullmatch(r"moby/buildkit:v\d+\.\d+\.\d+@sha256:[0-9a-f]{64}", image):
        problems.append(f"BUILDKIT_IMAGE {image!r} is not one version with its digest")
    if image != form:
        problems.append(f"BUILDKIT_IMAGE is {image}, but FORM_BUILDKIT in rust/ci/release_image.py is {form}: raise both "
                        "together, then start release.yml by hand on that branch to check the new builder's record")
    if "BUILDX_BUILDER" in (workflow.get("env") or {}):
        problems.append("the workflow's env chooses another builder (BUILDX_BUILDER)")
    for name, job in workflow["jobs"].items():
        steps = job.get("steps") or []
        uses = [str(step.get("uses", "")).partition("@")[0] for step in steps]
        for step, action in zip(steps, uses):
            given = step.get("with") or {}
            if action == "docker/setup-buildx-action":
                images = [opt.strip() for opt in str(given.get("driver-opts", "")).splitlines() if "image=" in opt]
                if (images != ["image=${{ env.BUILDKIT_IMAGE }}"] or {"endpoint", "append"} & given.keys()
                        or given.get("driver", "docker-container") != "docker-container"
                        or str(given.get("use", True)).lower() != "true"):
                    problems.append(f"{name} does not start its builder from BUILDKIT_IMAGE: {given}")
            elif action == "docker/build-push-action" and (
                    "builder" in given or "docker/setup-buildx-action" not in uses[:steps.index(step)]):
                problems.append(f"{name} builds an image without the builder started from BUILDKIT_IMAGE")
            if {"BUILDKIT_IMAGE", "BUILDX_BUILDER"} & (step.get("env") or {}).keys() or re.search(
                    r"BUILDKIT_IMAGE|BUILDX_BUILDER|buildx (?:create|use)\b", step.get("run") or ""):
                problems.append(f"{name} chooses a builder of its own in {step.get('name')!r}")
        if {"BUILDKIT_IMAGE", "BUILDX_BUILDER"} & (job.get("env") or {}).keys():
            problems.append(f"{name} chooses a builder of its own in its env")
    return problems


def test_both_images_are_built_by_the_buildkit_the_provenance_form_was_read_from(workflow):
    assert buildkit_problems(workflow, release_image.FORM_BUILDKIT) == []
    builders = [name for name, job in workflow["jobs"].items() for step in job.get("steps") or []
                if str(step.get("uses", "")).startswith("docker/setup-buildx-action@")]
    assert set(builders) == PG_BUILDS | PG_DISPATCH | DAEMON_BUILDS


def _action(job, action):
    step, = (s for s in job["steps"] if str(s.get("uses", "")).startswith(action + "@"))
    return step


def _setup(job):
    return _action(job, "docker/setup-buildx-action")


def _build(job):
    return _action(job, "docker/build-push-action")


NEXT_BUILDKIT = "moby/buildkit:v9.9.9@sha256:" + "0" * 64


def test_raising_buildkit_takes_both_places(workflow):
    workflow["env"]["BUILDKIT_IMAGE"] = NEXT_BUILDKIT
    problem, = buildkit_problems(workflow, release_image.FORM_BUILDKIT)
    assert "raise both together" in problem
    assert buildkit_problems(workflow, NEXT_BUILDKIT) == []
    # Another digest under the same version is another builder too.
    form = release_image.FORM_BUILDKIT
    workflow["env"]["BUILDKIT_IMAGE"] = form[:-1] + ("1" if form.endswith("0") else "0")
    assert buildkit_problems(workflow, release_image.FORM_BUILDKIT)


@pytest.mark.parametrize("image", ["moby/buildkit:buildx-stable-1", "moby/buildkit:v0.35.2", "moby/buildkit@sha256:" + "0" * 64])
def test_a_buildkit_without_version_and_digest_is_refused_in_both_places(workflow, image):
    workflow["env"]["BUILDKIT_IMAGE"] = image
    problem, = buildkit_problems(workflow, image)
    assert "is not one version with its digest" in problem


@pytest.mark.parametrize("job", ["pg-image-build", IMAGE_BUILD_JOB])
@pytest.mark.parametrize("change", [
    lambda job: _setup(job).pop("with"),
    lambda job: _setup(job)["with"].update({"driver-opts": "image=moby/buildkit:latest"}),
    lambda job: _setup(job)["with"].update(driver="remote", endpoint="tcp://builder:1234"),
    lambda job: _setup(job)["with"].update(use=False),
    lambda job: _setup(job)["with"].update(append="- endpoint: tcp://builder:1234"),
    lambda job: job["steps"].remove(_setup(job)),
    lambda job: _build(job).setdefault("env", {}).update(BUILDX_BUILDER="default"),
    lambda job: _build(job)["with"].update(builder="default"),
    lambda job: job.setdefault("env", {}).update(BUILDKIT_IMAGE="moby/buildkit:latest"),
    lambda job: job["steps"].insert(1, {"name": "Own", "run": 'echo "BUILDKIT_IMAGE=moby/buildkit:latest" >> "$GITHUB_ENV"'}),
    lambda job: job["steps"].insert(3, {"name": "Own", "run": "docker buildx create --use"}),
], ids=["setting-gone", "another-image", "remote-builder", "not-used", "second-node", "builder-gone",
        "step-env", "another-builder", "job-env", "written-env", "created"])
def test_an_image_job_with_another_builder_is_refused(workflow, job, change):
    change(workflow["jobs"][job])
    problems = buildkit_problems(workflow, release_image.FORM_BUILDKIT)
    assert problems and any(problem.startswith(f"{job} ") for problem in problems)


@pytest.mark.parametrize("setting", [
    {"version": "v0.39.1"}, {"driver": "docker-container"}, {"use": True},
    {"driver-opts": "network=host\nimage=${{ env.BUILDKIT_IMAGE }}\n"},
], ids=["buildx-version", "same-driver", "used", "another-option"])
def test_other_builder_settings_are_allowed(workflow, setting):
    _setup(workflow["jobs"]["pg-image-build"])["with"].update(setting)
    assert buildkit_problems(workflow, release_image.FORM_BUILDKIT) == []


def test_a_builder_chosen_for_the_whole_workflow_is_refused(workflow):
    workflow["env"]["BUILDX_BUILDER"] = "default"
    assert "BUILDX_BUILDER" in buildkit_problems(workflow, release_image.FORM_BUILDKIT)[0]


def test_all_five_clients_build_at_once_and_the_intel_one_runs_on_an_intel_mac(jobs):
    strategy = jobs["rust-assets"]["strategy"]
    assert strategy.keys() == {"fail-fast", "matrix"} and strategy["fail-fast"] is False
    runners = {row["target"]: row["os"] for row in strategy["matrix"]["include"]}
    assert set(runners) == set(release_assets.TARGETS)
    # Built on Apple silicon, so the packaged binary also runs on an Intel Mac.
    assert runners["x86_64-apple-darwin"] == runners["aarch64-apple-darwin"] == "macos-15"
    assert jobs["rust-assets"]["env"]["MACOSX_DEPLOYMENT_TARGET"] == "{}.{}".format(*macos_binary.MINIMUM_MACOS)
    check = jobs["rust-assets-intel-mac"]
    assert check["runs-on"] == "macos-15-intel"
    assert check["permissions"] == {"contents": "read"}
    download = next(s for s in check["steps"] if s.get("uses", "").startswith("actions/download-artifact@"))
    assert download["with"] == {"name": "native-release-binary-x86_64-apple-darwin", "path": "release-assets"}
    run = check["steps"][-1]["run"]
    assert '"$(uname -m)" != x86_64' in run
    assert run.splitlines()[-1] == "python rust/ci/release_assets.py smoke --target x86_64-apple-darwin"


def test_a_job_reads_only_jobs_it_needs(jobs):
    # GitHub leaves `needs.x` empty for a job that `needs` does not name, so a
    # condition on it is never true and the job is skipped without a failure.
    for name, job in jobs.items():
        assert set(re.findall(r"needs\.([\w-]+)", str(job))) <= set(needs_of(job)), name


@pytest.mark.parametrize("job", ["rust-assets-intel-mac", "rust-assets-bundle"])
def test_nothing_is_attached_or_approved_without_every_client_check(jobs, job):
    reachable = _reachable_jobs(jobs, "release", {job})
    assert not (PROTECTED_PUBLISHERS | {"rust-assets-publish"}) & reachable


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
    assert _reachable_jobs(jobs, "workflow_dispatch") == DISPATCH_JOBS
    for name in DISPATCH_JOBS:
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
    for name in NATIVE_ASSET_JOBS | PROTECTED_PUBLISHERS | DAEMON_BUILDS | PG_BUILDS:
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
    assert jobs["images"]["outputs"] == {"pg-digest": "${{ steps.publish.outputs.digest }}"}
    assert jobs["rust-image"]["outputs"] == {"digest": "${{ steps.publish.outputs.digest }}"}
    builds = {name for name, job in jobs.items() for s in job["steps"]
              if s.get("uses", "").startswith("docker/build-push-action@")}
    assert builds == PG_BUILDS | PG_DISPATCH | DAEMON_BUILDS
    for name in builds | {"images", "rust-image"}:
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
    for name in PG_BUILDS:
        job = jobs[name]
        assert needs_of(job) == ["approve"]
        assert _build(job)["with"] == {
            "context": "ops", "file": "ops/Dockerfile.pg", "platforms": "linux/${{ env.ARCH }}",
            "outputs": "type=oci,dest=${{ env.ARCHIVE }},name=${{ env.IMAGE }}"}
        steps = job["steps"]
        check = _step(job, "Check the pg image keeps the banks' collation libraries")
        assert steps.index(_build(job)) < steps.index(check) < steps.index(_action(job, "actions/upload-artifact"))
        assert 'previous="ghcr.io/${OWNER_LC}/pseudolife-pg:18"' in check["run"]
        assert 'pg_image_identity.py previous "$ARCHIVE" "$previous" "$ARCH"' in check["run"]
        assert 'pg_image_identity.py check "$pinned"' in check["run"]
    publish = jobs["images"]["steps"][-1]["run"]
    assert 'pseudolife-pg:18-${GITHUB_REF_NAME#v}' in publish and '--alias "${IMAGE%:*}:18"' in publish


def test_releases_publish_no_python_daemon_image(jobs):
    # The Python daemon is retired: from 0.26.0 no release builds or pushes
    # its image. The Rust daemon and PostgreSQL images stay.
    pushed = []
    for name, job in jobs.items():
        for step in job.get("steps", []):
            if step.get("uses", "").startswith("docker/build-push-action@"):
                assert step["with"]["file"] != "ops/Dockerfile.daemon", name
                pushed += [line.strip() for line in step["with"].get("tags", "").splitlines() if line.strip()]
            pushed += re.findall(r"IMAGE=(ghcr\.io/[^\s\"]+)", step.get("run", ""))
    assert pushed, "no image build found"
    repositories = {tag.rsplit(":", 1)[0].rsplit("/", 1)[-1] for tag in pushed}
    assert repositories == {"pseudolife-pg", "pseudolife-daemon-rust"}


def test_release_ready_dependency_guard_rejects_early_publication():
    for needs in (["images", "rust-image"], ["approve", "images", "rust-image"]):
        with pytest.raises(AssertionError):
            assert_ready_job_dependencies({"release-ready": {"needs": needs}})


def test_release_ready_does_not_run_when_the_rust_image_is_skipped(jobs):
    reachable = _reachable_jobs(jobs, "release", {"rust-image"})
    assert reachable == _reachable_jobs(jobs, "release") - {"rust-image", "release-ready"}
    # An image that was not built stops the release before the approval.
    assert not PROTECTED_PUBLISHERS & _reachable_jobs(jobs, "release", {IMAGE_BUILD_JOB})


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
    assert sorted(needs_of(jobs["approve"])) == ["rust-assets-publish", IMAGE_BUILD_JOB, "rust-image-build-arm64"]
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


@pytest.mark.parametrize("job", ["rust-image-build", "pg-image-build"])
def test_both_native_builds_report_their_own_digest(jobs, job):
    for suffix, runner in [("", "ubuntu-latest"), ("-arm64", "ubuntu-24.04-arm")]:
        build = jobs[job + suffix]
        assert build["runs-on"] == runner
        assert build["permissions"] == {"contents": "read"}
        assert build["steps"] == jobs[job]["steps"]
        assert build["outputs"] == {"digest": "${{ steps.image.outputs.digest }}"}
        assert _build(build)["with"]["platforms"] == "linux/${{ env.ARCH }}"
        assert "push" not in _build(build)["with"]
        assert "docker/login-action" not in str(build)
        assert "release-ready" not in _reachable_jobs(jobs, "release", {job + suffix})


def test_only_a_dispatch_can_exchange_native_banks(jobs):
    for job, mode in [("export-bank", "export"), ("restore-bank", "restore")]:
        assert "github.event_name == 'workflow_dispatch' && inputs.prove_bank" in jobs[job]["if"]
        assert jobs[job]["permissions"] == {"contents": "read"}
        assert "docker/login-action" not in str(jobs[job])
        assert f"release_bank.py {mode}" in str(jobs[job])
        assert jobs[job]["strategy"]["matrix"]["include"] == [
            {"os": "ubuntu-latest", "arch": "amd64", "peer": "arm64"},
            {"os": "ubuntu-24.04-arm", "arch": "arm64", "peer": "amd64"}]
    assert needs_of(jobs["export-bank"]) == ["check-indexes"]
    assert needs_of(jobs["restore-bank"]) == ["export-bank"]
    assert "bank-${{ matrix.peer }}" in str(jobs["restore-bank"])

def test_dispatch_checks_both_postgres_archives_without_waiting_for_the_clients(jobs):
    assert set(needs_of(jobs["check-indexes"])) == DAEMON_BUILDS | PG_DISPATCH
    assert not PG_DISPATCH & _reachable_jobs(jobs, "release")
    for name in PG_DISPATCH:
        dispatch = jobs[name]
        assert not needs_of(dispatch)
        release = jobs[name.replace("dispatch", "image-build")]
        for key in ("steps", "runs-on", "env", "permissions", "outputs"):
            assert dispatch[key] == release[key]
