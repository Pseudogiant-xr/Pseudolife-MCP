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

BRANCH = {"ref": "refs/heads/t3/some-branch", "default_branch": "master"}
MASTER = {"ref": "refs/heads/master", "default_branch": "master"}


def test_the_nightly_runs_the_pinned_leg_on_both_systems_once():
    # The nightly runs on the default branch, where unpinned Codex never runs,
    # whatever it is asked.
    for asked in ({}, BRANCH, MASTER):
        assert driver.plan("schedule", "newest", "windows-latest", 20, **asked) == {
            "legs": ["pinned"], "systems": ["ubuntu-latest", "windows-latest"], "iterations": [1]}


def test_a_dispatch_picks_its_leg_system_and_iterations():
    assert driver.plan("workflow_dispatch", "pinned", "windows-latest", 20) == {
        "legs": ["pinned"], "systems": ["windows-latest"], "iterations": list(range(1, 21))}
    assert driver.plan("workflow_dispatch", "both", "both", 1, **BRANCH) == {
        "legs": ["pinned", "newest"], "systems": ["ubuntu-latest", "windows-latest"], "iterations": [1]}
    assert driver.plan("workflow_dispatch", "newest", "ubuntu-latest", 2, **BRANCH)["legs"] == ["newest"]


@pytest.mark.parametrize("ref, default_branch, allowed", [
    ("refs/heads/master", "master", False),        # the default branch
    ("refs/heads/main", "main", False),            # whatever the default branch is called
    ("refs/heads/master", "main", False),          # master, even if the default moved
    ("refs/heads/t3/some-branch", "master", True),  # another branch
    ("refs/heads/master-old", "master", True),      # a near miss of the default's name
    ("refs/pull/2331/merge", "master", True),       # a pull request
    ("refs/pull/2331/head", "master", True),
    ("", "master", False),                          # no ref
    ("refs/heads/t3/x", "", False),                 # no default branch to compare with
    ("refs/tags/v0.30.0", "master", False),         # a tag: not a branch or a pull request
    ("refs/pull/x/merge", "master", False),
    ("master", "master", False),
])
def test_the_newest_leg_runs_only_on_a_ref_known_not_to_be_the_default_branch(ref, default_branch, allowed):
    assert (driver.newest_refusal(ref, default_branch) is None) is allowed


def test_both_legs_on_the_default_branch_run_the_pinned_leg_and_newest_alone_refuses():
    for where in (MASTER, {"ref": "", "default_branch": "master"}, {"ref": "refs/heads/x", "default_branch": ""}):
        assert driver.plan("workflow_dispatch", "both", "both", 1, **where)["legs"] == ["pinned"]
        with pytest.raises(SystemExit, match="does not run here: .*#2324"):
            driver.plan("workflow_dispatch", "newest", "both", 1, **where)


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


def test_the_plan_command_writes_a_github_output(tmp_path, capsys):
    out = tmp_path / "out"
    assert driver.main(["plan", "--event", "workflow_dispatch", "--leg", "newest", "--os", "ubuntu-latest",
                        "--iterations", "2", "--ref", "refs/heads/t3/x", "--default-branch", "master",
                        "--github-output", str(out)]) == 0
    written = dict(line.split("=", 1) for line in out.read_text(encoding="utf-8").splitlines())
    assert {key: json.loads(value) for key, value in written.items()} == {
        "legs": ["newest"], "systems": ["ubuntu-latest"], "iterations": [1, 2]}
    with pytest.raises(SystemExit):
        driver.main(["plan", "--event", "workflow_dispatch", "--iterations", "two"])
    # Both on the default branch: the pinned leg, and it says why.
    capsys.readouterr()
    assert driver.main(["plan", "--event", "workflow_dispatch", "--ref", "refs/heads/master",
                        "--default-branch", "master"]) == 0
    printed = capsys.readouterr().out
    assert 'legs=["pinned"]' in printed and "is the default branch" in printed and "#2324" in printed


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


@pytest.fixture(params=["linux", "windows"])
def host(request, monkeypatch):
    """Each supported runner's artifact, whatever this host is (macOS too)."""
    monkeypatch.setattr(driver, "platform_key", lambda: request.param)
    return driver.PLATFORMS[request.param]


def serve(monkeypatch, responses):
    seen = []

    def get(url, *, accept="application/json", limit, attempts=3, timeout=120):
        seen.append(url)
        if url not in responses:
            raise driver.CouldNotRun("fetch", f"a response from {url}", "no such URL in this test")
        return responses[url]

    monkeypatch.setattr(driver, "http_get", get)
    return seen


def test_the_pinned_leg_runs_only_bytes_with_the_pinned_sha512(tmp_path, monkeypatch, host):
    platform, triple, name = host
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


def test_a_newest_release_equal_to_the_pin_downloads_nothing_when_the_pinned_leg_runs(tmp_path, monkeypatch, host):
    platform, triple, name = host
    meta = {"dist-tags": {"latest": driver.PINNED, platform: f"{driver.PINNED}-{platform}"}}
    seen = serve(monkeypatch, {driver.REGISTRY: json.dumps(meta).encode()})
    assert driver.fetch("newest", tmp_path, planned=("pinned", "newest"), **BRANCH) == {
        "version": driver.PINNED, "same": "true", "codex": ""}
    assert seen == [driver.REGISTRY]


def test_a_newest_only_run_tests_the_pinned_release_itself(tmp_path, monkeypatch, host):
    # No pinned job in this run to lean on: the newest leg runs the
    # scenario, on bytes checked against the pinned sha512.
    platform, triple, name = host
    good = tarball([(f"package/vendor/{triple}/bin/{name}", b"binary")])
    meta = {"dist-tags": {"latest": driver.PINNED, platform: f"{driver.PINNED}-{platform}"}}
    seen = serve(monkeypatch, {driver.REGISTRY: json.dumps(meta).encode(),
                               driver.tarball_url(driver.PINNED, platform): good})
    monkeypatch.setitem(driver.INTEGRITY, (driver.PINNED, platform), driver.sha512_integrity(good))
    for planned in ((), ("newest",)):
        outputs = driver.fetch("newest", tmp_path / str(len(planned)), planned=planned, **BRANCH)
        assert outputs["same"] == "false" and Path(outputs["codex"]).read_bytes() == b"binary"
    assert f"{driver.REGISTRY}/{driver.PINNED}-{platform}" not in seen


def test_the_newest_leg_refuses_on_the_default_branch_before_any_download(tmp_path, monkeypatch, host):
    seen = serve(monkeypatch, {})
    for where in (MASTER, {}, {"ref": "refs/tags/v1", "default_branch": "master"}):
        with pytest.raises(driver.CouldNotRun, match="never runs on the default branch.*#2324"):
            driver.fetch("newest", tmp_path, planned=("newest",), **where)
    assert seen == [] and not tmp_path.joinpath("codex").exists()


def test_the_planned_legs_are_read_strictly():
    assert driver.planned_legs('["pinned","newest"]') == ("pinned", "newest")
    for text in ("", "[", '"pinned"', '{"pinned": 1}', '["latest"]'):
        assert "pinned" not in driver.planned_legs(text), text


@pytest.mark.parametrize("tags", [
    {"latest": "0.178.0-alpha.3"},
    {"latest": None},
    {"latest": "0.178.0"},  # no platform tag that agrees
])
def test_the_newest_leg_refuses_a_tag_it_does_not_recognise(tmp_path, monkeypatch, host, tags):
    serve(monkeypatch, {driver.REGISTRY: json.dumps({"dist-tags": tags}).encode()})
    with pytest.raises(driver.CouldNotRun):
        driver.fetch("newest", tmp_path, **BRANCH)


def test_the_newest_leg_checks_the_registrys_integrity_and_tarball(tmp_path, monkeypatch, host):
    platform, triple, name = host
    data = tarball([(f"package/vendor/{triple}/bin/{name}", b"new")])
    url = driver.tarball_url("9.9.9", platform)
    meta = {"dist-tags": {"latest": "9.9.9", platform: f"9.9.9-{platform}"}}
    doc = {"dist": {"tarball": url, "integrity": driver.sha512_integrity(data)}}
    serve(monkeypatch, {driver.REGISTRY: json.dumps(meta).encode(),
                        f"{driver.REGISTRY}/9.9.9-{platform}": json.dumps(doc).encode(), url: data})
    assert driver.fetch("newest", tmp_path / "ok", **BRANCH)["version"] == "9.9.9"
    doc["dist"]["tarball"] = "https://example.com/codex.tgz"
    serve(monkeypatch, {driver.REGISTRY: json.dumps(meta).encode(),
                        f"{driver.REGISTRY}/9.9.9-{platform}": json.dumps(doc).encode(), url: data})
    with pytest.raises(driver.CouldNotRun, match="the tarball at"):
        driver.fetch("newest", tmp_path / "bad", **BRANCH)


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
    # Codex's own answer is compared whole: the files' fallback also starts
    # "needs-approval: " and must not pass for it.
    assert driver.STALE_RUNTIME == STALE_RUNTIME and not STALE_FILE.startswith(driver.STALE_RUNTIME)
    source = (ROOT / "rust/shim/src/cli/update/clients/codex.rs").read_text(encoding="utf-8")
    assert f'"{driver.STALE_RUNTIME.removeprefix("needs-approval: ")}"' in source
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

@pytest.mark.parametrize("nt", [True, False])
def test_the_environment_keeps_no_credential_setting_or_home(tmp_path, nt):
    # Each platform's allowlist, whatever this host is: SystemRoot is Windows's.
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1")
    scenario.dead = "http://127.0.0.1:9"
    inherited = {"PATH": "/usr/bin", "SystemRoot": "C:\\Windows", "GITHUB_TOKEN": "x", "GH_TOKEN": "x",
                 "OPENAI_API_KEY": "x", "CODEX_HOME": "/real", "PSEUDOLIFE_MCP_TOKEN": "x", "AWS_SECRET": "x",
                 "HOME": "/home/real", "USERPROFILE": "C:\\Users\\<user>", "APPDATA": "real", "ANTHROPIC_X": "x",
                 "ACTIONS_RUNTIME_URL": "x", "RUNNER_TEMP": "x", "GITHUB_WORKSPACE": "x", "SSH_AUTH_SOCK": "x",
                 "XDG_CONFIG_HOME": "/home/real/.config", "TMPDIR": "/tmp", "HTTPS_PROXY": "http://proxy:3128",
                 "http_proxy": "http://proxy:3128", "ALL_PROXY": "socks5://proxy", "NO_PROXY": "example.com"}
    env = driver.scratch_environment(inherited, scenario, nt=nt)
    assert env["PATH"] == "/usr/bin"
    assert env.get("SystemRoot") == ("C:\\Windows" if nt else None)
    for key in ("GITHUB_TOKEN", "GH_TOKEN", "OPENAI_API_KEY", "AWS_SECRET", "ANTHROPIC_X", "ACTIONS_RUNTIME_URL",
                "RUNNER_TEMP", "GITHUB_WORKSPACE", "SSH_AUTH_SOCK", "PSEUDOLIFE_MCP_TOKEN"):
        assert key not in env, key
    scratch = str(scenario.scratch)
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "TMPDIR", "CODEX_HOME"):
        assert env[key].startswith(scratch), key
    assert env["PSEUDOLIFE_MCP_DAEMON_URL"] == "http://127.0.0.1:9"
    # Every endpoint is loopback, and no proxy sits in front of it.
    assert not {key for key in env if key.lower() in ("https_proxy", "http_proxy", "all_proxy")}
    assert env["NO_PROXY"] == env["no_proxy"] == "127.0.0.1,localhost"


@pytest.mark.parametrize("nt", [True, False])
def test_codex_gets_only_the_variables_it_is_known_to_need(tmp_path, nt):
    # An allowlist: a hand run on a dev machine must not hand a database URL,
    # a token under a name no pattern knows, or a desktop bus to Codex.
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1")
    scenario.dead = "http://127.0.0.1:9"
    known = ({"Path": "C:\\bin", "SystemRoot": "C:\\Windows", "ComSpec": "cmd.exe", "PATHEXT": ".EXE",
              "ProgramFiles(x86)": "C:\\pf86", "NUMBER_OF_PROCESSORS": "4"} if nt
             else {"PATH": "/usr/bin", "LANG": "C.UTF-8", "TERM": "xterm"})
    unknown = {"DATABASE_URL": "postgres://u:p@db/bank", "PGPASSFILE": "x", "MY_SERVICE_PAT": "x",
               "DBUS_SESSION_BUS_ADDRESS": "x", "DISPLAY": ":0", "PSModulePath": "x", "COMPUTERNAME": "x",
               "USERDOMAIN": "x", "EDITOR": "vim", "SSL_CERT_FILE": "x"}
    if not nt:
        # A near miss: on Linux a variable's name is case-sensitive.
        unknown.update({"path": "/opt/evil", "Lang": "x"})
    env = driver.scratch_environment({**known, **unknown}, scenario, nt=nt)
    for key, value in known.items():
        assert env[key] == value, key
    assert not set(unknown) & set(env)
    assert set(env) - set(known) == set(driver.SCRATCH_VARIABLES) | {"PSEUDOLIFE_MCP_DAEMON_URL"}


@pytest.mark.parametrize("name", ["codex", "codex.exe", "codex.cmd", "codex.bat", "codex.com"])
def test_doctors_file_form_cannot_find_a_codex_on_path(tmp_path, name):
    # Every name either platform's launcher could find, whatever this host is.
    with_codex, without = tmp_path / "a", tmp_path / "b"
    with_codex.mkdir()
    without.mkdir()
    (with_codex / name).write_text("", encoding="utf-8")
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


def test_the_workflow_runs_unpinned_codex_nowhere_near_the_default_branch():
    loaded = workflow()
    plan = loaded["jobs"]["plan"]["steps"][-1]
    assert plan["env"]["REF"] == "${{ github.ref }}"
    assert plan["env"]["DEFAULT_BRANCH"] == "${{ github.event.repository.default_branch }}"
    assert '--ref "$REF" --default-branch "$DEFAULT_BRANCH"' in plan["run"]
    fetch = next(step for step in loaded["jobs"]["hooks"]["steps"] if step.get("name") == "Fetch Codex")
    assert fetch["env"]["PLANNED"] == "${{ needs.plan.outputs.legs }}"
    assert fetch["env"]["REF"] == "${{ github.ref }}"
    assert '--planned "$PLANNED" --ref "$REF" --default-branch "$DEFAULT_BRANCH"' in fetch["run"]
    # The header says what a job can and cannot do, and why.
    header = WORKFLOW.read_text(encoding="utf-8").split("\nname:", 1)[0]
    for said in ("holds no secret", "no", "write Actions caches", "Restrictions for accessing a", "#2330",
                 "refused-connection path is not covered", "as any pinned dependency in CI is"):
        assert said in header, said


def test_a_dispatch_never_cancels_a_pending_nightly():
    assert workflow()["concurrency"] == {"group": "codex-hooks-${{ github.ref }}-${{ github.event_name }}",
                                         "cancel-in-progress": False}


def test_the_scenario_stops_in_time_to_keep_its_result():
    hooks = workflow()["jobs"]["hooks"]
    first = hooks["steps"][0]
    assert first["name"] == "Start the job's clock"
    minutes = int(re.search(r"\+ (\d+) \* 60", first["run"]).group(1))
    assert "REAL_CODEX_HOOKS_DEADLINE" in first["run"] and minutes < hooks["timeout-minutes"]
    scenario = next(step for step in hooks["steps"] if step.get("name") == "Run the hook scenario")
    assert '--deadline "$REAL_CODEX_HOOKS_DEADLINE"' in scenario["run"]


# --- The driver's own safety ----------------------------------------------------------

def test_work_is_never_a_directory_the_driver_did_not_make(tmp_path):
    mine = tmp_path / "work"
    driver.claim_work(mine)
    assert (mine / driver.WORK_MARK).is_file()
    (mine / "logs").mkdir()
    driver.claim_work(mine)          # its own: emptied and marked again
    assert sorted(p.name for p in mine.iterdir()) == [driver.WORK_MARK]
    empty = tmp_path / "empty"
    empty.mkdir()
    driver.claim_work(empty)
    other = tmp_path / "checkout"
    other.mkdir()
    (other / "precious.txt").write_text("keep", encoding="utf-8")
    with pytest.raises(driver.CouldNotRun, match="0 prepare: expected --work to be missing, empty or made by"):
        driver.claim_work(other)
    assert (other / "precious.txt").read_text(encoding="utf-8") == "keep"


def test_the_deadline_cuts_a_command_and_refuses_one_it_cannot_fit():
    assert driver.time_left(None, 150, 0, "5 x", "turn") == (150, False)
    assert driver.time_left(1000, 150, 0, "5 x", "turn") == (150, False)
    assert driver.time_left(100, 150, 0, "5 x", "turn") == (100, True)
    with pytest.raises(driver.CouldNotRun, match="5 x: expected time before the job's bound to run turn"):
        driver.time_left(105, 150, 100, "5 x", "turn")


def run_options(tmp_path):
    return driver.argparse.Namespace(codex="codex", native="native", checkout=str(ROOT), work=str(tmp_path / "w"),
                                     leg="pinned", version="0.177.1", result=str(tmp_path / "result.json"),
                                     deadline=None)


@pytest.mark.parametrize("prepare, scenario, code, outcome, step", [
    (None, driver.Failed("8 turn after the update", "hook lines", "none"), driver.FAILED, "failed",
     "8 turn after the update"),
    (None, KeyError("dist-tags"), driver.FAILED, "failed", "5 turn after approval"),
    (ValueError("release.json is not JSON"), None, driver.COULD_NOT_RUN, "could-not-run", "0 prepare"),
    (None, None, driver.PASSED, "passed", None),
])
def test_the_verdict_is_written_before_cleanup_and_survives_it(tmp_path, monkeypatch, prepare, scenario, code,
                                                                outcome, step):
    def fake_prepare(self):
        if prepare:
            raise prepare

    def fake_scenario(self):
        self.step = "5 turn after approval"
        if scenario:
            raise scenario

    def failing_close(self, failed=False):
        # The verdict is already on disk when cleanup starts.
        assert json.loads((tmp_path / "result.json").read_text(encoding="utf-8"))["outcome"] == outcome
        self.swept.append("123 leftover")
        raise PermissionError("the scratch home is still in use")

    monkeypatch.setattr(driver.Scenario, "prepare", fake_prepare)
    monkeypatch.setattr(driver.Scenario, "scenario", fake_scenario)
    monkeypatch.setattr(driver.Scenario, "close", failing_close)
    assert driver.run(run_options(tmp_path)) == code
    result = json.loads((tmp_path / "result.json").read_text(encoding="utf-8"))
    assert result["outcome"] == outcome and result.get("step") == step
    assert result["swept"] == ["123 leftover"] and "PermissionError" in result["cleanup_errors"][0]


def row(pid, ppid, started, command="", env=""):
    return {"pid": pid, "ppid": ppid, "started": started, "command": command, "env": env}


def test_only_a_process_proven_this_runs_is_a_leftover():
    marker = "/tmp/w/scratch-0123456789ab"
    rows = [
        row(10, 1, 500, f"pwsh -File {marker}/codex-home/plugins/lifecycle.ps1"),  # its command line
        row(11, 10, 600, "curl http://127.0.0.1:1/api/hook/session-start"),       # a child of a proven one
        row(12, 11, 700, "sleep 60"),                                             # and its child
        row(13, 10, 400, "older than its parent: the parent's PID was reused"),
        row(20, 1, 800, "bash hook.sh", env=f"CODEX_HOME={marker}/codex-home"),   # its environment
        row(30, 99, 900, "app-server, child of a process this run started"),
        row(31, 99, 100, "child of an earlier holder of that PID"),
        row(40, 1, 950, "someone else's codex exec"),
        row(41, 40, 960, "someone else's hook"),
        row(50, 1, 990, f"the driver itself {marker}"),
        row(51, 50, 995, "the driver's own process query, a child of the driver"),
    ]
    found = {r["pid"] for r in driver.select_leftovers(rows, marker, [(99, 850)], own=50)}
    assert found == {10, 11, 12, 20, 30}


def test_equal_start_times_match_and_distant_ones_never_do():
    assert driver.same_start(1_000_000, 1_000_000) and not driver.same_start(1_000_000, 2_000_000)


# same_start reads the host's own os.name; each branch is tested only on its
# host, and the other host's report shows it skipped.
@pytest.mark.skipif(driver.os.name != "nt", reason="Windows's start-time precision; Linux's is exact")
def test_windows_start_times_compare_at_cims_microsecond():
    # CIM reports microseconds, GetProcessTimes 100 ns.
    assert driver.same_start(1_000_000, 1_000_009) and not driver.same_start(1_000_000, 1_000_030)


@pytest.mark.skipif(driver.os.name == "nt", reason="Linux's start times are exact; Windows's compare at microseconds")
def test_linux_start_times_compare_exactly():
    assert not driver.same_start(1_000_000, 1_000_009)


def test_the_scenario_leaves_the_cleanup_its_time(tmp_path, monkeypatch):
    seen = []
    monkeypatch.setattr(driver.Scenario, "prepare", lambda self: None)
    monkeypatch.setattr(driver.Scenario, "scenario", lambda self: seen.append(self.deadline))
    monkeypatch.setattr(driver.Scenario, "close", lambda self, failed=False: None)
    options = run_options(tmp_path)
    options.deadline = 10_000.0
    assert driver.run(options) == driver.PASSED
    assert seen == [10_000.0 - driver.CLEANUP_SECONDS] and driver.CLEANUP_SECONDS >= 60


class FakeProcess:
    """A command that never ends by itself: no real process is started."""
    pid = 4242
    returncode = None

    def __init__(self, *args, **kwargs):
        self.calls = []

    def communicate(self, timeout=None):
        self.calls.append(timeout)
        if len(self.calls) == 1:
            raise driver.subprocess.TimeoutExpired("codex", timeout)
        return b"partial output", None

    def kill(self):
        self.calls.append("kill")


def fake_scenario(tmp_path, monkeypatch, deadline):
    monkeypatch.setattr(driver.subprocess, "Popen", FakeProcess)
    monkeypatch.setattr(driver, "process_started", lambda process: None)
    stopped = []
    monkeypatch.setattr(driver.Scenario, "stop_tree", lambda self, process: stopped.append(process.pid))
    monkeypatch.setattr(driver, "sweep_leftovers", lambda marker, roots=(): [])
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1",
                               deadline=deadline)
    scenario.logs.mkdir(parents=True)
    scenario.cwd, scenario.env, scenario.step = tmp_path, {}, "5 turn after approval"
    return scenario, stopped


def test_a_command_that_outlives_its_own_limit_is_a_timeout_the_step_reports(tmp_path, monkeypatch):
    scenario, stopped = fake_scenario(tmp_path, monkeypatch, deadline=None)
    code, text = scenario.run("turn-approved", ["codex", "exec"], timeout=150)
    assert code is None and text.startswith("[timed out after 150s]") and stopped == [4242]


def test_a_command_cut_by_the_jobs_deadline_could_not_run(tmp_path, monkeypatch):
    scenario, stopped = fake_scenario(tmp_path, monkeypatch, deadline=driver.time.time() + 40)
    with pytest.raises(driver.CouldNotRun) as raised:
        scenario.run("turn-approved", ["codex", "exec"], timeout=150)
    # Only what was seen: the job's deadline cut it; slow or hung is unknown.
    said = str(raised.value)
    assert re.search(r"5 turn after approval: expected turn-approved to finish within its own limit of 150s; "
                     r"got cut by the job's deadline after \d+s: whether it was slow or hung is not known", said), said
    assert "not a hang" not in said and "slow runner" not in said
    assert stopped == [4242]
    assert "[timed out after" in next(scenario.logs.iterdir()).read_text(encoding="utf-8")


def test_a_timeout_stops_only_what_is_proven_and_the_leader_by_its_handle(tmp_path, monkeypatch):
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1")
    marker = str(scenario.scratch)
    scenario.roots = [(4242, 1000)]
    rows = [row(4242, 1, 1000, "codex exec"), row(4243, 4242, 1100, "pwsh hook"),
            row(4244, 4242, 900, "an older process whose parent PID was 4242 before"),
            row(5000, 1, 1200, "someone else")]
    stops = []
    monkeypatch.setattr(driver, "snapshot", lambda: rows)
    monkeypatch.setattr(driver, "stop_process", lambda pid, started: stops.append(pid) or True)
    monkeypatch.setattr(driver.os, "killpg", lambda *args: None, raising=False)
    leader = FakeProcess()
    scenario.stop_tree(leader)
    assert sorted(stops) == [4242, 4243] and leader.calls == ["kill"]
    assert driver.os.getpid() not in stops and marker


class FakeQuery:
    """The Windows process query: no real process is started."""
    pid = 4343

    def __init__(self, *args, returncode=0, stdout=b"[]", stderr=b"", hangs=False, **kwargs):
        self.returncode, self.out, self.err, self.hangs, self.calls = returncode, stdout, stderr, hangs, []

    def communicate(self, timeout=None):
        self.calls.append(timeout)
        if self.hangs:
            raise driver.subprocess.TimeoutExpired("pwsh", timeout)
        return self.out, self.err

    def kill(self):
        self.calls.append("kill")


def windows_query(monkeypatch, **kwargs):
    if driver.os.name != "nt":
        pytest.skip("the process query is Windows's; Linux reads /proc")
    made = []
    monkeypatch.setattr(driver.subprocess, "Popen", lambda *a, **k: made.append(FakeQuery(**kwargs)) or made[-1])
    return made


def test_a_failed_process_query_is_an_error_not_a_clean_sweep(monkeypatch):
    windows_query(monkeypatch, returncode=1, stdout=b"", stderr=b"Get-CimInstance: access denied")
    with pytest.raises(RuntimeError, match="the process query exited 1: Get-CimInstance: access denied"):
        driver.snapshot()


def test_a_process_query_that_hangs_is_cut_within_its_share_of_the_cleanup(monkeypatch):
    made = windows_query(monkeypatch, hangs=True)
    with pytest.raises(RuntimeError, match=f"the process query did not answer within {driver.SNAPSHOT_SECONDS}s"):
        driver.snapshot()
    assert made[0].calls == [driver.SNAPSHOT_SECONDS, "kill", driver.KILL_SECONDS]


def test_the_cleanup_reserve_covers_every_wait_after_the_deadline():
    # After the scenario's deadline at most one command is still being
    # stopped: stop_tree's process query, the wait for its output, then
    # close's process query and its files. Each query is cut and killed.
    query = driver.SNAPSHOT_SECONDS + driver.KILL_SECONDS
    assert 2 * query + driver.STOP_SECONDS + driver.FILES_SECONDS <= driver.CLEANUP_SECONDS


@pytest.mark.parametrize("trouble", ["write", "interrupt"])
def test_cleanup_runs_when_the_verdict_cannot_be_written_or_the_run_is_interrupted(tmp_path, monkeypatch, trouble):
    closed = []
    monkeypatch.setattr(driver.Scenario, "prepare", lambda self: None)
    monkeypatch.setattr(driver.Scenario, "close", lambda self, failed=False: closed.append(failed))
    if trouble == "write":
        monkeypatch.setattr(driver.Scenario, "scenario", lambda self: None)

        def full(path, result):
            raise OSError(28, "No space left on device")
        monkeypatch.setattr(driver, "write_result", full)
        with pytest.raises(OSError, match="No space left"):
            driver.run(run_options(tmp_path))
    else:
        def interrupted(self):
            raise KeyboardInterrupt
        monkeypatch.setattr(driver.Scenario, "scenario", interrupted)
        with pytest.raises(KeyboardInterrupt):
            driver.run(run_options(tmp_path))
    assert closed and closed[0] is (trouble == "interrupt")


# --- What each step can prove -------------------------------------------------------

def approval_scenario(tmp_path, monkeypatch):
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1")
    scenario.codex_home.mkdir(parents=True)
    scenario.logs.mkdir(parents=True)
    scenario.counts = driver.handlers(ROOT / "plugin/hooks/hooks.json")
    scenario.env = {}
    scenario.offline = FakeStub("hooks daemon", driver.HOOKS_DAEMON_EXPECTED, [])
    scenario.stubs = [scenario.offline]

    def installer(label, argv, env=None, timeout=0):
        scenario.offline.requests.append(("GET", "/health"))
        return 1, json.dumps(driver.INSTALLER_OUTCOME)
    monkeypatch.setattr(scenario, "run", installer)
    want = sum(count for event, count in scenario.counts.items() if event in driver.CODEX_EVENTS)
    keys = [f"pseudolife-memory@pseudolife-mcp:hooks/hooks.json:{index}" for index in range(want)]

    def approved(contents):
        (scenario.codex_home / "config.toml").write_text("".join(
            f'[hooks.state."{key}"]\ntrusted_hash = "sha256:same"\ntrusted_content_hash = "sha256:{content}"\n'
            for key, content in zip(keys, contents)), encoding="utf-8")
    return scenario, keys, approved


def test_approving_again_must_replace_every_handlers_content_hash(tmp_path, monkeypatch):
    # The approvals from step 4 are still in config.toml at step 10, so an
    # approval that writes nothing would pass a count.
    scenario, keys, approved = approval_scenario(tmp_path, monkeypatch)
    approved(["old"] * len(keys))
    first = scenario.approve("4 approve", "approve")
    assert sorted(first) == sorted(keys)
    with pytest.raises(driver.Failed, match=rf"10 approve again: expected every one of the {len(keys)} handlers' "
                                            rf"trusted_content_hash to change from step 4's; got {len(keys)} unchanged"):
        scenario.approve("10 approve again", "approve-again", replaced=first)
    approved(["old"] + ["new"] * (len(keys) - 1))
    with pytest.raises(driver.Failed, match="got 1 unchanged"):
        scenario.approve("10 approve again", "approve-again", replaced=first)
    approved(["new"] * len(keys))
    scenario.approve("10 approve again", "approve-again", replaced=first)


def test_the_copy_an_update_changes_must_resolve_inside_the_scratch_codex_home(tmp_path):
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, tmp_path / "work", "pinned", "0.177.1")
    outside = tmp_path / "checkout" / "plugin"
    outside.mkdir(parents=True)
    original = b'{"version": "1.2.3"}'
    (outside / "release.json").write_bytes(original)
    for copy in (outside, scenario.codex_home / ".." / ".." / ".." / "checkout" / "plugin"):
        scenario.copy = copy
        with pytest.raises(driver.Failed, match="7 update the plugin copy: expected the installed copy's "
                                                "release.json inside the scratch Codex home"):
            scenario.change_copy()
        assert (outside / "release.json").read_bytes() == original
    inside = scenario.codex_home / "plugins" / "cache" / "x" / "local"
    inside.mkdir(parents=True)
    (inside / "release.json").write_bytes(original)
    scenario.copy = inside
    scenario.change_copy()
    assert (inside / "release.json").read_bytes() == b'{"version": "91.2.3"}'


@pytest.mark.parametrize("step, ask", [("6 doctor after approval", True), ("12 doctor after approving again", True),
                                       ("6 doctor after approval", False)])
def test_a_doctor_step_claims_only_what_its_line_can_show(monkeypatch, step, ask):
    # doctor prints the files' verdict when Codex cannot be asked, and both
    # print "current": steps 6 and 12 cannot show Codex answered; step 9 can.
    scenario = driver.Scenario(Path("codex"), Path("native"), ROOT, Path("work"), "pinned", "0.177.1")
    for name in ("start", "install", "change_copy"):
        monkeypatch.setattr(scenario, name, lambda: None)
    monkeypatch.setattr(scenario, "turn", lambda *args: None)
    monkeypatch.setattr(scenario, "approve", lambda *args, **kwargs: {})

    def doctor(at, label, *, ask_codex):
        if at == step and ask_codex == ask:
            return "disabled: whatever"
        if at.startswith("9"):
            return driver.STALE_RUNTIME if ask_codex else STALE_FILE
        return driver.DOCTOR_CURRENT
    monkeypatch.setattr(scenario, "doctor", doctor)
    with pytest.raises(driver.Failed) as raised:
        scenario.scenario()
    said = str(raised.value)
    assert said.startswith(step) and "asking Codex" not in said
    if ask:
        assert "step 9 alone shows doctor reached Codex" in said


# Daemon paths the hook scripts name that only events the scenario never
# reaches call (Stop, StopFailure, SubagentStart, SubagentStop): a turn the
# model stub refuses ends before them.
OTHER_EVENT_CALLS = {"park-gate", "subagent", "turn-end", "woke"}


def test_every_daemon_path_a_hook_script_names_is_one_the_stub_expects_or_a_known_other_events():
    # The reverse of the check above: a hook that gains a daemon call fails
    # here, at review, not first in the nightly.
    expected = {path.removeprefix("/api/hook/") for _, path in driver.HOOKS_DAEMON_EXPECTED
                if path.startswith("/api/hook/")}
    hooks = ROOT / "plugin/hooks"
    for script in [*hooks.glob("*.sh"), hooks / "lifecycle.ps1"]:
        named = set(re.findall(r"api/hook/([a-z-]+)", script.read_text(encoding="utf-8")))
        assert named <= expected | OTHER_EVENT_CALLS, (script.name, sorted(named - expected - OTHER_EVENT_CALLS))
    # The scripts the scenario's events run name only expected paths.
    manifest = json.loads((hooks / "hooks.json").read_text(encoding="utf-8"))["hooks"]
    for event in ("SessionStart", "UserPromptSubmit", "SessionEnd"):
        for group in manifest[event]:
            for handler in group["hooks"]:
                script = re.search(r"hooks/([a-z-]+\.sh)", handler["command"]).group(1)
                text = (hooks / script).read_text(encoding="utf-8")
                for sourced in re.findall(r'^\. "\$\(dirname "\$\{BASH_SOURCE\[0\]\}"\)/([a-z-]+\.sh)"', text, re.M):
                    text += (hooks / sourced).read_text(encoding="utf-8")
                assert set(re.findall(r"api/hook/([a-z-]+)", text)) <= expected, (event, script)


def test_every_action_is_pinned_by_a_full_commit_sha():
    # Each `uses:` names a 40-character commit with its tag or branch in a
    # trailing comment, resolved through the GitHub API (the pull request
    # records the table); a tag or branch can move, a commit cannot.
    lines = [line.strip() for line in WORKFLOW.read_text(encoding="utf-8").splitlines()
             if re.match(r"\s*-?\s*uses:", line)]
    assert lines
    for line in lines:
        assert re.fullmatch(r"-?\s*uses: [\w.-]+/[\w.-]+@[0-9a-f]{40} # [\w.-]+", line), line
