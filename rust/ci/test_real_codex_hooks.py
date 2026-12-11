"""Offline checks of the real-Codex hook driver and its nightly workflow.

The scenario itself needs a real Codex and runs in
.github/workflows/codex-hooks.yml; these tests pin what the driver parses,
what it expects, what it refuses, and the workflow's no-secret shape."""
import base64
import collections
import hashlib
import io
import json
import re
import tarfile
import urllib.request
from pathlib import Path

import pytest
import yaml

import ci_budget
import real_codex_hooks as driver

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/codex-hooks.yml"


def workflow():
    return yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))


# --- plan ----------------------------------------------------------------------

def test_the_nightly_runs_every_leg_on_both_systems_once():
    assert driver.plan("schedule", "pinned", "windows-latest", 20) == {
        "legs": ["pinned", "newest"], "systems": ["ubuntu-latest", "windows-latest"], "iterations": [1]}


def test_a_dispatch_picks_its_leg_system_and_iterations():
    assert driver.plan("workflow_dispatch", "pinned", "windows-latest", 20) == {
        "legs": ["pinned"], "systems": ["windows-latest"], "iterations": list(range(1, 21))}
    assert driver.plan("workflow_dispatch", "both", "both", 1) == driver.plan("schedule", "x", "y", 0)


@pytest.mark.parametrize("event, leg, system, iterations", [
    ("push", "both", "both", 1),
    ("pull_request", "both", "both", 1),
    ("workflow_dispatch", "latest", "both", 1),
    ("workflow_dispatch", "both", "macos-latest", 1),
    ("workflow_dispatch", "both", "both", 0),
    ("workflow_dispatch", "both", "both", 21),
])
def test_the_plan_refuses_what_it_does_not_recognise(event, leg, system, iterations):
    with pytest.raises(SystemExit):
        driver.plan(event, leg, system, iterations)


def test_the_plan_command_writes_a_github_output(tmp_path):
    out = tmp_path / "out"
    assert driver.main(["plan", "--event", "workflow_dispatch", "--leg", "newest", "--os", "ubuntu-latest",
                        "--iterations", "2", "--github-output", str(out)]) == 0
    written = dict(line.split("=", 1) for line in out.read_text(encoding="utf-8").splitlines())
    assert {key: json.loads(value) for key, value in written.items()} == {
        "legs": ["newest"], "systems": ["ubuntu-latest"], "iterations": [1, 2]}
    with pytest.raises(SystemExit):
        driver.main(["plan", "--event", "workflow_dispatch", "--iterations", "two"])


# --- fetch -----------------------------------------------------------------------

def test_the_pin_names_a_release_and_a_sha512_for_every_platform():
    assert driver.RELEASE.match(driver.PINNED)
    platforms = {platform for platform, _, _ in driver.PLATFORMS.values()}
    assert {key for key in driver.INTEGRITY if key[0] == driver.PINNED} == {(driver.PINNED, p) for p in platforms}
    for integrity in driver.INTEGRITY.values():
        assert integrity.startswith("sha512-")
        assert len(base64.b64decode(integrity[len("sha512-"):], validate=True)) == 64


class Link:
    """A link member of the given TarInfo type."""

    def __init__(self, kind):
        self.kind = kind


def tarball(members):
    """A gzipped tarball of (name, bytes or Link)."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as bundle:
        for name, content in members:
            info = tarfile.TarInfo(name)
            if isinstance(content, bytes):
                info.size = len(content)
                bundle.addfile(info, io.BytesIO(content))
            else:
                info.type, info.linkname = content.kind, "/etc/passwd"
                bundle.addfile(info)
    return buffer.getvalue()


def serve(monkeypatch, responses):
    seen = []

    def get(url, *, accept="application/json", limit, attempts=3):
        seen.append(url)
        if url not in responses:
            raise driver.CouldNotRun("fetch", f"a response from {url}", "no such URL in this test")
        return responses[url]

    monkeypatch.setattr(driver, "http_get", get)
    return seen


def test_the_pinned_leg_runs_only_bytes_with_the_pinned_sha512(tmp_path, monkeypatch):
    platform, triple, name = driver.PLATFORMS[driver.platform_key()]
    good = tarball([(f"package/vendor/{triple}/bin/{name}", b"binary")])
    url = driver.tarball_url(driver.PINNED, platform)
    serve(monkeypatch, {url: good})
    monkeypatch.setitem(driver.INTEGRITY, (driver.PINNED, platform), driver.sha512_integrity(good))
    outputs = driver.fetch("pinned", tmp_path / "ok")
    assert outputs["version"] == driver.PINNED and outputs["same"] == "false"
    assert Path(outputs["codex"]).read_bytes() == b"binary"
    monkeypatch.setitem(driver.INTEGRITY, (driver.PINNED, platform), driver.sha512_integrity(b"other"))
    with pytest.raises(driver.CouldNotRun, match="fetch: expected"):
        driver.fetch("pinned", tmp_path / "bad")
    assert not (tmp_path / "bad").exists()


def test_a_newest_release_equal_to_the_pin_downloads_nothing(tmp_path, monkeypatch):
    platform = driver.PLATFORMS[driver.platform_key()][0]
    meta = {"dist-tags": {"latest": driver.PINNED, platform: f"{driver.PINNED}-{platform}"}}
    seen = serve(monkeypatch, {driver.REGISTRY: json.dumps(meta).encode()})
    assert driver.fetch("newest", tmp_path) == {"version": driver.PINNED, "same": "true", "codex": ""}
    assert seen == [driver.REGISTRY]


@pytest.mark.parametrize("tags", [
    {"latest": "0.178.0-alpha.3"},
    {"latest": None},
    {"latest": "0.178.0"},  # no platform tag that agrees
])
def test_the_newest_leg_refuses_a_tag_it_does_not_recognise(tmp_path, monkeypatch, tags):
    serve(monkeypatch, {driver.REGISTRY: json.dumps({"dist-tags": tags}).encode()})
    with pytest.raises(driver.CouldNotRun):
        driver.fetch("newest", tmp_path)


def test_the_newest_leg_checks_the_registrys_integrity_and_tarball(tmp_path, monkeypatch):
    platform, triple, name = driver.PLATFORMS[driver.platform_key()]
    data = tarball([(f"package/vendor/{triple}/bin/{name}", b"new")])
    url = driver.tarball_url("9.9.9", platform)
    meta = {"dist-tags": {"latest": "9.9.9", platform: f"9.9.9-{platform}"}}
    doc = {"dist": {"tarball": url, "integrity": driver.sha512_integrity(data)}}
    serve(monkeypatch, {driver.REGISTRY: json.dumps(meta).encode(),
                        f"{driver.REGISTRY}/9.9.9-{platform}": json.dumps(doc).encode(), url: data})
    assert driver.fetch("newest", tmp_path / "ok")["version"] == "9.9.9"
    doc["dist"]["tarball"] = "https://example.com/codex.tgz"
    serve(monkeypatch, {driver.REGISTRY: json.dumps(meta).encode(),
                        f"{driver.REGISTRY}/9.9.9-{platform}": json.dumps(doc).encode(), url: data})
    with pytest.raises(driver.CouldNotRun, match="the tarball at"):
        driver.fetch("newest", tmp_path / "bad")


@pytest.mark.parametrize("member", [("../outside", b"x"), ("/abs/file", b"x"), ("package/link", Link(tarfile.SYMTYPE)),
                                    ("package/hard", Link(tarfile.LNKTYPE))])
def test_extraction_refuses_anything_but_plain_files_under_the_destination(tmp_path, member):
    archive = tmp_path / "a.tgz"
    archive.write_bytes(tarball([("package/ok", b"ok"), member]))
    with pytest.raises(driver.CouldNotRun, match="plain files"):
        driver.safe_extract(archive, tmp_path / "out")
    assert not (tmp_path / "out" / "package" / "ok").exists()


def test_a_network_error_is_could_not_run_after_retries(monkeypatch):
    calls = []

    def refuse(*args, **kwargs):
        calls.append(args)
        raise OSError("connection refused")

    monkeypatch.setattr(urllib.request, "urlopen", refuse)
    monkeypatch.setattr(driver.time, "sleep", lambda seconds: None)
    with pytest.raises(driver.CouldNotRun, match="connection refused"):
        driver.http_get("https://example.com/x", limit=10)
    assert len(calls) == 3


# --- What the driver reads -------------------------------------------------------

def test_hook_lines_count_each_line_and_ignore_the_rest():
    text = ("warning: Codex could not find bubblewrap\r\nhook: SessionStart\r\nhook: SessionStart Completed\r\n"
            "ERROR: refused\nhook: UserPromptSubmit\nhook: UserPromptSubmit Failed\n")
    assert driver.hook_lines(text) == collections.Counter({
        "hook: SessionStart": 1, "hook: SessionStart Completed": 1,
        "hook: UserPromptSubmit": 1, "hook: UserPromptSubmit Failed": 1})


def test_the_expected_hook_lines_come_from_the_plugins_hooks_json():
    counts = driver.handlers(ROOT / "plugin/hooks/hooks.json")
    assert driver.expected_lines(counts, None) == collections.Counter()
    completed = driver.expected_lines(counts, "Completed")
    assert completed["hook: SessionStart"] == completed["hook: SessionStart Completed"] == counts["SessionStart"]
    assert completed["hook: UserPromptSubmit Completed"] == counts["UserPromptSubmit"]
    assert counts["SessionStart"] > 0 and counts["UserPromptSubmit"] > 0
    # Every event Codex runs is one the plugin declares; the plugin's others
    # (StopFailure) are Claude Code's.
    assert driver.CODEX_EVENTS <= set(counts)


def rollout_line(role, kinds, text):
    return json.dumps({"type": "response_item", "payload": {
        "type": "message", "role": role, "content": [{"type": "input_text", "text": text}],
        "internal_chat_message_metadata_passthrough": {
            "content_item_kinds": kinds, "content_item_metadata": [{"provenance": {"type": "harness", "hook": True}}]}}})


def test_hook_contexts_are_the_developer_messages_codex_marks_as_hook_context():
    text = "\n".join([
        rollout_line("developer", ["hooks.additional_context"], "Pseudolife-MCP: session briefing unavailable."),
        rollout_line("developer", ["environment_context"], "not a hook"),
        rollout_line("user", ["hooks.additional_context"], "not a developer message"),
        "not json", "",
    ])
    assert driver.hook_contexts(text) == ["Pseudolife-MCP: session briefing unavailable."]


def test_the_hook_text_codex_recorded_is_each_platforms_offline_text():
    # The texts Codex 0.177.1 recorded on the Windows dev VM and a Linux dev
    # box: the scenario requires them verbatim in the installed copy's hooks.
    hooks = (ROOT / "plugin/hooks/lifecycle.ps1").read_text(encoding="utf-8")
    assert ("Pseudolife-MCP: session briefing unavailable. Try memory_search once before treating memory as "
            "offline; check the daemon health and MCP registration if it fails.") in hooks
    shell = (ROOT / "plugin/hooks/session-start.sh").read_text(encoding="utf-8")
    assert ("Pseudolife-MCP: the memory daemon did not answer the session-start hook. Try memory_stats before "
            "treating memory as offline; then check the configured daemon and credential files.") in shell


def test_the_json_readers_take_the_report_a_command_printed():
    assert driver.last_json('log line\n{"a": 1}\n{"status": "unavailable"}\n\n') == {"status": "unavailable"}
    assert driver.last_json("no json\n{broken\n") is None
    assert driver.first_json('noise {"codex_hooks": "current", "x": {"y": 1}} trailing') == {
        "codex_hooks": "current", "x": {"y": 1}}
    assert driver.first_json("[1, 2]") is None


STALE_FILE = ("needs-approval: by the plugin's files, Codex approved the PseudoLife PreToolUse, SessionEnd, "
              "SessionStart, Stop, SubagentStart, SubagentStop, UserPromptSubmit hooks for an earlier copy of the "
              "plugin and refuses to run them until they are approved again (pseudolife-mcp doctor asks Codex and "
              "confirms when Codex can be reached): open /hooks in the Codex CLI or Settings > Hooks in the Codex "
              "app, approve the PseudoLife handlers, then start a new session")
STALE_RUNTIME = ("needs-approval: Open /hooks in the Codex CLI or Settings > Hooks in the Codex app. Review and "
                 "trust the Pseudolife handlers, then start a new session.")


def test_the_plugin_contents_cause_is_recognised_and_nothing_else_is():
    # doctor's two lines on both dev machines after the copy changed.
    assert driver.STALE_FILE.match(STALE_FILE)
    assert STALE_RUNTIME.startswith(driver.STALE_RUNTIME)
    for other in ("current", STALE_RUNTIME, "needs-approval: by the plugin's files, Codex has not approved",
                  "plugin-managed: Codex runs the plugin's hooks; refresh its missing copy"):
        assert not driver.STALE_FILE.match(other), other


def test_the_installer_outcome_is_the_one_its_source_prints():
    texts = "".join(path.read_text(encoding="utf-8")
                    for path in (ROOT / "rust/shim/src/cli/installer").rglob("*.rs"))
    assert driver.INSTALLER_OUTCOME["recovery"] in texts
    assert driver.INSTALLER_OUTCOME["status"] == "unavailable" and driver.INSTALLER_OUTCOME["source"] == "plugin"


def test_a_failure_line_names_the_leg_version_system_step_and_expectation():
    error = driver.Failed("8 turn after the update", "hook lines {'hook: SessionStart Failed': 3}", "none")
    assert driver.message("pinned", "0.177.1", "windows-latest", error) == (
        "Real Codex hooks failed: pinned Codex 0.177.1 on windows-latest: step 8 turn after the update: "
        "expected hook lines {'hook: SessionStart Failed': 3}; got none")
    error = driver.CouldNotRun("fetch", "a response from https://registry.npmjs.org/@openai/codex", "timeout")
    assert driver.message("newest", "", "ubuntu-latest", error).startswith(
        "Real Codex hooks could not run: newest Codex unknown on ubuntu-latest: step fetch: expected")
    assert error.exit_code == driver.COULD_NOT_RUN and driver.Failed("x", "y", "z").exit_code == driver.FAILED


# --- The stubs ---------------------------------------------------------------------

def test_the_health_stub_carries_every_field_doctor_reads_with_the_daemons_types():
    golden = json.loads((ROOT / "rust/daemon/harness/goldens/config.json").read_text(encoding="utf-8"))
    health = golden["responses"][0]["json"]
    body = driver.health_body("0.29.0", "0" * 64)
    assert set(body) == set(driver.HEALTH_FIELDS) <= set(health)
    for key in driver.HEALTH_FIELDS:
        assert type(body[key]) is type(health[key]), key
    doctor = (ROOT / "rust/shim/src/cli/doctor/mod.rs").read_text(encoding="utf-8")
    for key in driver.HEALTH_FIELDS:
        assert f'get("{key}")' in doctor, key


def test_the_stub_digest_is_the_daemons():
    source = (ROOT / "rust/daemon/src/health.rs").read_text(encoding="utf-8")
    listed = re.search(r"const HOOK_SCRIPTS: \[&str; \d+\] = \[(.*?)\];", source, re.S).group(1)
    assert tuple(re.findall(r'"([^"]+)"', listed)) == driver.DIGEST_SCRIPTS


def test_the_digest_reads_crlf_as_lf(tmp_path):
    for name in driver.DIGEST_SCRIPTS:
        (tmp_path / name).write_bytes(b"line\r\n")
    lf = tmp_path / "lf"
    lf.mkdir()
    for name in driver.DIGEST_SCRIPTS:
        (lf / name).write_bytes(b"line\n")
    assert driver.hooks_digest(tmp_path) == driver.hooks_digest(lf)
    expected = hashlib.sha256(b"".join(n.encode() + b"\0line\n\0" for n in driver.DIGEST_SCRIPTS)).hexdigest()
    assert driver.hooks_digest(lf) == expected


def test_every_daemon_call_the_test_expects_is_one_both_hook_shells_make():
    hooks = ROOT / "plugin/hooks"
    windows = (hooks / "lifecycle.ps1").read_text(encoding="utf-8")
    shell = "".join(path.read_text(encoding="utf-8") for path in hooks.glob("*.sh"))
    assert driver.TURN_CALLS | driver.INSTALLER_CALLS <= driver.HOOKS_DAEMON_EXPECTED
    for method, path in driver.HOOKS_DAEMON_EXPECTED - driver.INSTALLER_CALLS:
        assert path.startswith("/api/hook/")
        name = path.removeprefix("/api/")
        assert name in windows and name in shell, path
    # The stub tells the hooks no daemon is there.
    assert driver.HOOKS_DAEMON_REFUSAL and "unavailable" in json.dumps(driver.HOOKS_DAEMON_REFUSAL)


# No test here opens a socket: rust.yml's eval shard runs rust/ci on
# windows-latest, and the stubs' sockets are exercised by every nightly run.

def test_only_the_requests_a_stub_expects_pass():
    requests = [("GET", "/health"), ("POST", "/mcp"), ("DELETE", "/bank"), ("GET", "/health"), ("PUT", "/x")]
    assert driver.unexpected(requests, driver.HEALTH_EXPECTED) == [("DELETE", "/bank"), ("PUT", "/x")]
    assert driver.unexpected([("POST", "/v1/responses")], driver.MODEL_EXPECTED) == []
    assert driver.unexpected([("GET", "/v1/models")], driver.MODEL_EXPECTED) == [("GET", "/v1/models")]


class FakeStub:
    def __init__(self, name, expected, requests):
        self.name, self.expected, self.requests = name, expected, requests

    def unexpected(self):
        return driver.unexpected(self.requests, self.expected)


def test_an_unexpected_request_fails_the_step(tmp_path):
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1")
    scenario.stubs = [FakeStub("daemon", driver.HEALTH_EXPECTED, [("GET", "/health")]),
                      FakeStub("model", driver.MODEL_EXPECTED, [("POST", "/v1/responses"), ("GET", "/v1/models")])]
    with pytest.raises(driver.Failed, match="step 5: expected only .* at the model stub; got GET /v1/models"):
        scenario.audit("step 5")
    scenario.stubs[1].requests.pop()
    scenario.audit("step 5")


# --- Isolation ---------------------------------------------------------------------

def test_the_environment_keeps_no_credential_setting_or_home(tmp_path):
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1")
    scenario.dead = "http://127.0.0.1:9"
    inherited = {"PATH": "/usr/bin", "SystemRoot": "C:\\Windows", "GITHUB_TOKEN": "x", "GH_TOKEN": "x",
                 "OPENAI_API_KEY": "x", "CODEX_HOME": "/real", "PSEUDOLIFE_MCP_TOKEN": "x", "AWS_SECRET": "x",
                 "HOME": "/home/real", "USERPROFILE": "C:\\Users\\<user>", "APPDATA": "real", "ANTHROPIC_X": "x",
                 "ACTIONS_RUNTIME_URL": "x", "RUNNER_TEMP": "x", "GITHUB_WORKSPACE": "x", "SSH_AUTH_SOCK": "x",
                 "XDG_CONFIG_HOME": "/home/real/.config", "TMPDIR": "/tmp"}
    env = driver.scratch_environment(inherited, scenario)
    assert env["PATH"] == "/usr/bin" and env["SystemRoot"] == "C:\\Windows"
    for key in ("GITHUB_TOKEN", "GH_TOKEN", "OPENAI_API_KEY", "AWS_SECRET", "ANTHROPIC_X", "ACTIONS_RUNTIME_URL",
                "RUNNER_TEMP", "GITHUB_WORKSPACE", "SSH_AUTH_SOCK", "PSEUDOLIFE_MCP_TOKEN"):
        assert key not in env, key
    scratch = str(scenario.scratch)
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "TMPDIR", "CODEX_HOME"):
        assert env[key].startswith(scratch), key
    assert env["PSEUDOLIFE_MCP_DAEMON_URL"] == "http://127.0.0.1:9"


def test_doctors_file_form_cannot_find_a_codex_on_path(tmp_path):
    with_codex, without = tmp_path / "a", tmp_path / "b"
    with_codex.mkdir()
    without.mkdir()
    (with_codex / ("codex.exe" if driver.os.name == "nt" else "codex")).write_text("", encoding="utf-8")
    joined = driver.os.pathsep.join([str(with_codex), str(without)])
    assert driver.path_without_codex(joined) == str(without)


# --- The workflow ------------------------------------------------------------------

def test_the_workflow_runs_nightly_and_by_hand_only_and_is_not_a_pull_request_workflow():
    loaded = workflow()
    assert set(loaded[True]) == {"schedule", "workflow_dispatch"}
    assert loaded[True]["schedule"] == [{"cron": "53 18 * * *"}]
    assert WORKFLOW.name not in ci_budget.pull_request_workflows()


def test_no_job_holds_a_secret_or_a_write_permission():
    loaded = workflow()
    text = WORKFLOW.read_text(encoding="utf-8")
    assert loaded["permissions"] == {"contents": "read"}
    for name, job in loaded["jobs"].items():
        assert job["permissions"] == {"contents": "read"}, name
        assert "environment" not in job, name
        for step in job["steps"]:
            if str(step.get("uses", "")).startswith("actions/checkout@"):
                assert step["with"]["persist-credentials"] is False, name
    assert "secrets." not in text and "github.token" not in text and "GITHUB_TOKEN" not in text
    assert ": write" not in text


def test_the_hooks_job_runs_every_planned_leg_five_at_a_time():
    jobs = workflow()["jobs"]
    hooks = jobs["hooks"]
    assert hooks["needs"] == "plan"
    assert hooks["strategy"] == {"fail-fast": False, "max-parallel": 5, "matrix": {
        "leg": "${{ fromJSON(needs.plan.outputs.legs) }}",
        "os": "${{ fromJSON(needs.plan.outputs.systems) }}",
        "iteration": "${{ fromJSON(needs.plan.outputs.iterations) }}"}}
    assert set(jobs["plan"]["outputs"]) == {"legs", "systems", "iterations"}
    assert hooks["runs-on"] == "${{ matrix.os }}"
    assert hooks["name"] == "Real Codex hooks / ${{ matrix.leg }} / ${{ matrix.os }} / ${{ matrix.iteration }}"
    assert isinstance(hooks["timeout-minutes"], int)


def test_a_newest_leg_equal_to_the_pin_stops_before_the_build():
    steps = workflow()["jobs"]["hooks"]["steps"]
    names = [step.get("name") or step.get("uses") for step in steps]
    fetch = names.index("Fetch Codex")
    assert steps[fetch]["id"] == "fetch"
    after = steps[fetch + 1:]
    for step in after:
        if step.get("id") == "cache_week":
            # The weekly cache name may not be conditional (rust/ci/test_workflow.py).
            assert "if" not in step
            continue
        assert "steps.fetch.outputs.same == 'false'" in step["if"], step.get("name") or step.get("uses")
    assert names.index("Build the native client the hook test runs") < names.index("Run the hook scenario")


def test_the_build_reads_the_rust_jobs_cache_with_its_environment():
    def cargo(env):
        return {k: str(v) for k, v in (env or {}).items() if k.startswith(("CARGO", "RUST"))}
    rust_yml = yaml.safe_load((ROOT / ".github/workflows/rust.yml").read_text(encoding="utf-8"))
    expected = {**cargo(rust_yml.get("env")), **cargo(rust_yml["jobs"]["rust"].get("env"))}
    loaded = workflow()
    job = loaded["jobs"]["hooks"]
    cache = next(step for step in job["steps"] if str(step.get("uses", "")).startswith("Swatinem/rust-cache@"))
    assert {**cargo(loaded.get("env")), **cargo(job.get("env")), **cargo(cache.get("env"))} == expected
    assert cache["with"]["shared-key"] == "rust" and cache["with"]["save-if"] is False


def test_the_scenario_step_passes_matrix_values_through_the_environment():
    for step in workflow()["jobs"]["hooks"]["steps"]:
        assert "${{" not in str(step.get("run", "")), step.get("name")
    plan = workflow()["jobs"]["plan"]["steps"][-1]
    assert "${{" not in plan["run"]
