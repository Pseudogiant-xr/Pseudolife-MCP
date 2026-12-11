"""Every workflow runs only pinned third-party code (rust/ci/workflow_pins.py).

The first test is the guard the `guards` job runs on every pull request: it
reads this checkout's workflows, offline, and names each unpinned action,
pip install or download with its file, line, reason and fix. The rest feed
the guard synthetic workflows, near misses included, and drive the pin
script's parsing and rewriting with a fake upstream (no network).
"""
from __future__ import annotations

import io
import textwrap
import urllib.request
from pathlib import Path

import pytest

from rust.ci import workflow_pins as pins

SHA = "11d5960a326750d5838078e36cf38b85af677262"
OTHER_SHA = "0057852bfaa89a56745cba8c7296529d2fc39830"
DIGEST = "a" * 64
DIGEST_B = "b" * 64


def test_every_workflow_runs_only_pinned_code(monkeypatch):
    def offline(*args, **kwargs):
        raise AssertionError("the guard read the network")

    monkeypatch.setattr(urllib.request, "urlopen", offline)
    findings = pins.check()
    assert not findings, "unpinned code in a workflow:\n" + "\n".join(map(str, findings))


# --- synthetic workflows -----------------------------------------------------

def make_root(tmp_path: Path, steps: str, files: dict[str, str] | None = None, *, jobs: str | None = None,
              name: str = "ci.yml") -> Path:
    workflows = tmp_path / ".github" / "workflows"
    workflows.mkdir(parents=True, exist_ok=True)
    body = jobs if jobs is not None else "jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n" + textwrap.indent(
        textwrap.dedent(steps), "      ")
    (workflows / name).write_text("on: push\n" + body, encoding="utf-8")
    for path, text in (files or {}).items():
        target = tmp_path / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(textwrap.dedent(text), encoding="utf-8")
    return tmp_path


def findings(root: Path, name: str = "ci.yml") -> list[pins.Finding]:
    return pins.check_workflow(root / ".github" / "workflows" / name, root)


def reasons(root: Path, name: str = "ci.yml") -> list[str]:
    return [finding.reason for finding in findings(root, name)]


HASHED = f"""\
    # a comment
    PyYAML==6.0.4 \\
        --hash=sha256:{DIGEST} \\
        --hash=sha256:{DIGEST_B}
    tzdata==2026.6 ; sys_platform == "win32" --hash=sha256:{DIGEST}
    """
GAP = "pytest==9.2.0\nmcp==2.2.0  # the SDK\n"


LOCAL_ACTION = {".github/actions/local/action.yml": """\
    name: local
    runs:
      using: composite
      steps:
        - shell: bash
          run: echo local
    """}


@pytest.mark.parametrize("uses", [
    "./.github/actions/local",
    f"actions/checkout@{SHA} # v4",
    f"github/codeql-action/init@{SHA} # v4",
    f'"actions/checkout@{SHA}" # v4',
])
def test_a_pinned_or_local_action_passes(tmp_path, uses):
    assert findings(make_root(tmp_path, f"- uses: {uses}\n", LOCAL_ACTION)) == []


@pytest.mark.parametrize(("step", "why"), [
    ("- uses: actions/checkout@main", "a branch or tag name"),
    ("- shell: bash\n  run: pip install requests", "names a package on the command line"),
    ("- uses: ./.github/actions/inner", "names no action.yml"),
])
def test_a_local_composite_action_is_read_like_a_workflow(tmp_path, step, why):
    action = "name: local\nruns:\n  using: composite\n  steps:\n" + textwrap.indent(step, "    ") + "\n"
    root = make_root(tmp_path, "- uses: ./.github/actions/local\n", {".github/actions/local/action.yml": action})
    found = findings(root)
    assert len(found) == 1 and why in found[0].reason and found[0].file == ".github/actions/local/action.yml", found


def test_a_local_action_without_an_action_file_is_refused(tmp_path):
    [finding] = findings(make_root(tmp_path, "- uses: ./.github/actions/missing\n"))
    assert "names no action.yml" in finding.reason and finding.line == 6


@pytest.mark.parametrize(("uses", "why"), [
    ("actions/checkout@v4", "a version tag"),
    ("actions/checkout@v4.1.2", "a version tag"),
    ("dtolnay/rust-toolchain@stable", "a branch or tag name"),
    ("actions/checkout@11d5960", "a short sha"),
    ("actions/checkout@" + "g" * 40, "not a lowercase hexadecimal commit sha"),
    ("actions/checkout@" + SHA.upper(), "not a lowercase hexadecimal commit sha"),
    (f"actions/checkout@{SHA}", "no trailing comment"),
    (f"docker://alpine@sha256:{DIGEST}", "runs a container image"),
    ("docker://alpine:3.20", "runs a container image"),
    ("checkout", "not an owner/repo@ref reference"),
])
def test_an_action_by_a_movable_or_unreadable_ref_is_refused(tmp_path, uses, why):
    found = findings(make_root(tmp_path, f"- uses: {uses}\n"))
    assert len(found) == 1 and why in found[0].reason
    assert found[0].line == 6 and found[0].file == ".github/workflows/ci.yml"
    assert found[0].fix


def test_a_reusable_workflow_must_be_pinned_too(tmp_path):
    jobs = ("jobs:\n"
            "  tagged:\n    uses: owner/repo/.github/workflows/x.yml@v1\n"
            f"  pinned:\n    uses: owner/repo/.github/workflows/x.yml@{SHA} # v1\n"
            "  local:\n    uses: ./.github/workflows/x.yml\n")
    found = findings(make_root(tmp_path, "", jobs=jobs))
    assert [(finding.line, "a version tag" in finding.reason) for finding in found] == [(4, True)]


def test_the_message_names_file_line_reason_and_fix(tmp_path):
    [finding] = findings(make_root(tmp_path, "- uses: actions/checkout@v4\n"))
    text = str(finding)
    assert text.startswith(".github/workflows/ci.yml:6: ")
    assert "write --action actions/checkout@v4" in text and "Fix:" in text


# --- pip ---------------------------------------------------------------------

def test_a_hash_checked_install_of_a_hashed_file_passes(tmp_path):
    root = make_root(tmp_path, "- run: 'python -m pip install --no-compile --require-hashes --only-binary=:all: -r req/h.txt'\n",
                     {"req/h.txt": HASHED})
    assert findings(root) == []


@pytest.mark.parametrize(("command", "why"), [
    ("python -m pip install -r req/h.txt", "without --require-hashes"),
    ("python -m pip install --require-hashes -r req/h.txt", "without --only-binary=:all:"),
    ("python -m pip install --require-hashes -r req/unhashed.txt", "pins pyyaml without a hash"),
    ("python -m pip install --require-hashes -r req/range.txt", "does not pin one version"),
    ("python -m pip install --require-hashes -r req/missing.txt", "does not exist"),
    ("python -m pip install --require-hashes --only-binary=:all: -r req/h.txt -r rust/ci/requirements-tests.txt", "mixes hashed"),
    ("python -m pip install --require-hashes -r rust/ci/requirements-tests.txt", "carry no hashes"),
    ("python -m pip install -r rust/ci/requirements-evals.txt", "does not pin one version"),
])
def test_a_requirement_file_install_that_is_not_fully_pinned_is_refused(tmp_path, command, why):
    root = make_root(tmp_path, f"- run: |\n    {command}\n", {
        "req/h.txt": HASHED, "req/unhashed.txt": "pyyaml==6.0.4\n", "req/range.txt": "psycopg>=3.3\n",
        "rust/ci/requirements-tests.txt": GAP, "rust/ci/requirements-evals.txt": "numpy>=2\n"})
    found = reasons(root)
    assert len(found) == 1 and why in found[0], found


def test_the_exact_pinned_gap_files_pass_unhashed_in_a_command_of_their_own(tmp_path):
    root = make_root(tmp_path, "- run: pip install -r rust/ci/requirements-tests.txt -r rust/ci/requirements-harness.txt\n",
                     {"rust/ci/requirements-tests.txt": GAP, "rust/ci/requirements-harness.txt": "numpy==2.4.6\n"})
    assert findings(root) == []


@pytest.mark.parametrize("command", [
    "pip install pyyaml",
    "pip3 install pyyaml",
    "pip3.11 install pyyaml",
    "python -m pip install pyyaml",
    "python3 -m pip install 'mcp==2.2.0'",
    "python3.11 -X utf8 -m pip install pyyaml",
    "py -m pip install pyyaml",
    "& $python -m pip install --no-compile httpx",
    "python -m pip install -U pip",
    "python -m pip install --upgrade pip",
    "pip install -e .",
    "sudo -E pip install pyyaml",
    "FOO=1 pip install pyyaml",
    "if ! pip install pyyaml; then exit 1; fi",
    'version="$(pip install pyyaml && echo ok)"',
    "pip install --index-url https://example.com/simple -r req/h.txt",
])
def test_every_pip_form_is_seen(tmp_path, command):
    root = make_root(tmp_path, f"- run: |\n    {command}\n", {"req/h.txt": HASHED})
    assert len(findings(root)) == 1, command


def test_a_pip_call_inside_a_multi_line_script_is_seen_at_its_line(tmp_path):
    steps = """\
    - name: Install
      shell: pwsh
      run: |
        $runtime = Join-Path $env:RUNNER_TEMP 'x'
        # pip install would be fine here
        python -m pip install `
          pyyaml
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    """
    [finding] = findings(make_root(tmp_path, steps))
    assert finding.line == 11 and "'pyyaml'" in finding.reason


@pytest.mark.parametrize("command", [
    "# pip install pyyaml",
    'echo "pip install pyyaml"',
    "echo pip install pyyaml",
    "Write-Host 'run pip install pyyaml'",
    "throw 'run `pip install -r x` first'",
    "printf '%s\\n' 'python -m pip install x'",
    "python -m pip list",
    "pip --version",
    "pip freeze > frozen.txt",
    "npm ci",
    "cargo build --locked -j 4",
    "cargo nextest run --locked --profile ci",
    "python -m pytest -q tests/test_pip_install.py",
    "gh api repos/owner/repo/actions/runs",
    "gh api -X GET repos/owner/repo/commits",
    "curl --fail http://127.0.0.1:8765/health",
    "Invoke-WebRequest http://localhost:8080/api/health -UseBasicParsing",
    "curl -s http://[::1]:9/v1",
])
def test_near_misses_are_not_flagged(tmp_path, command):
    assert findings(make_root(tmp_path, f"- run: |\n    {command}\n")) == []



def shell_step(command: str, shell: str | None = None, directory: str | None = None) -> str:
    return ("- name: s\n" + (f"  shell: {shell}\n" if shell else "")
            + (f"  working-directory: {directory}\n" if directory else "")
            + "  run: |\n" + textwrap.indent(command, "    ") + "\n")


GAP_FILES = {"rust/ci/requirements-tests.txt": GAP, "rust/ci/requirements-x.txt": HASHED}


# Every way the reviews found to run pip, a download or an installer that a
# reader splitting lines on whitespace missed; each must be refused.
@pytest.mark.parametrize(("command", "shell"), [
    ("py -3 -m pip install requests", None),
    ("py -3.11 -m pip install requests", None),
    ("python -um pip install requests", None),
    ("python -Im pip install requests", None),
    ("python -mpip install requests", None),
    ("python -m pip.__main__ install requests", None),
    ("pip --proxy http://proxy.example:8080 install requests", None),
    ("pip --timeout 60 install requests", None),
    ("pip --python /usr/bin/python3 install requests", None),
    ('ARGS="install requests"\npip $ARGS', None),
    ("pip ${{ matrix.opt }} install requests", None),
    ("${{ matrix.pip }} install requests", None),
    ("pip config set global.index-url https://index.example/simple", None),
    ("echo `pip install requests`", None),
    ('echo "$(pip install requests)"', None),
    ("x=1#; pip install requests", None),
    ("echo 'start\n'; pip install requests; echo '\nend'", None),
    ("bash -c 'pip install requests'", None),
    ('sh -ec "pip install requests"', None),
    ("pwsh -Command 'pip install requests'", None),
    ('eval "pip install requests"', None),
    ("trap 'pip install requests' EXIT", None),
    ("bash <<'EOF'\npip install requests\nEOF", None),
    # a nested script built from a variable is refused even when it looks harmless
    ('bash -c "$SCRIPT"', None),
    ('eval "echo $VERSION"', None),
    ("pwsh -Command $script", None),
    ("bash <<EOF\necho $HOME\nEOF", None),
    ("cmd /c pip install requests", "pwsh"),
    ('Invoke-Expression "pip install requests"', "pwsh"),
    ("$out = python -m pip install requests", "pwsh"),
    ("timeout 600 pip install requests", None),
    ("xargs pip install < list.txt", None),
    ("nice -n 10 pip install requests", None),
    ("sudo -u root pip install requests", None),
    ("env -u FOO pip install requests", None),
    ("export PIP_INDEX_URL=https://index.example/simple", None),
    ("PIP_INDEX_URL=https://index.example/simple pip install -r rust/ci/requirements-tests.txt", None),
    ("$env:PIP_INDEX_URL = 'https://index.example/simple'", "pwsh"),
    ('echo "PIP_EXTRA_INDEX_URL=https://index.example/simple" >> "$GITHUB_ENV"', None),
    ("cp ci-pip.conf ~/.config/pip/pip.conf", None),
    ("uvx ruff check", None),
    ("uv sync", None),
    ("python -m pipx run black .", None),
    ("(New-Object Net.WebClient).DownloadFile('https://example.com/x.exe', 'x.exe')", "pwsh"),
    ("python -c \"import urllib.request as u; u.urlretrieve('https://example.com/x', 'x')\"", None),
    ("npx evil-pkg", "/bin/bash -e {0}"),
    ("cargo install tool", "/bin/bash -e {0}"),
    ("p^ip install requests", "cmd"),
    ("pip install -r /tmp/requirements-x.txt", None),
    ("pip install -r rust/../../outside.txt", None),
    ("cd rust\npip install -r ci/requirements-tests.txt", None),
])
def test_a_pip_call_download_or_installer_in_any_shell_form_is_refused(tmp_path, command, shell):
    assert findings(make_root(tmp_path, shell_step(command, shell), GAP_FILES)), command


# The legitimate forms a stricter reader must still pass.
@pytest.mark.parametrize(("command", "shell", "directory"), [
    ('python -m pip install --require-hashes --only-binary=:all: -r rust/ci/requirements-x.txt > "$RUNNER_TEMP/pip.log" 2>&1', None, None),
    ("python -m pip install --require-hashes --only-binary=:all: -r rust/ci/requirements-x.txt 2>&1 | tee pip.log", None, None),
    ("python -m pip install --require-hashes --only-binary=:all: -r rust/ci/requirements-x.txt *> pip.log", "pwsh", None),
    ("python -m pip install --require-hashes --only-binary=:all: -rrust/ci/requirements-x.txt", None, None),
    ("python -m pip install --require-hashes --only-binary=:all: --requirement=rust/ci/requirements-x.txt", None, None),
    ("python -m pip install --require-hashes --only-binary=:all: --requirement rust/ci/requirements-x.txt", None, None),
    ("pip install -r ../rust/ci/requirements-tests.txt", None, "rust"),
    ("python -m pip install --require-hashes --only-binary :all: \\\n  -r rust/ci/requirements-x.txt", None, None),
    ("& $python -m pip install --no-compile --require-hashes --only-binary=:all: -r rust/ci/requirements-x.txt\n"
     "if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }", "pwsh", None),
    ("timeout 600 cargo test --locked", None, None),
    ("sudo chown -R 10001:10001 \"$RUNNER_TEMP/x\"", None, None),
    ("trap 'sudo chown -R \"$(id -u)\" \"$RUNNER_TEMP/x\"' EXIT", None, None),
    ("bash -c 'echo \"$BASH_VERSION\"'", None, None),
    ("cat > \"$RUNNER_TEMP/notes.yml\" <<'YAML'\nrun: pip install requests\nYAML\necho done", None, None),
    ("echo '$(pip install requests)'", None, None),
    ("Write-Host \"run `pip install` by hand\"", "pwsh", None),
    ("$rows = @(${{ matrix.rows }})", "pwsh", None),
    ("grep -q x <<<\"$files\"", None, None),
    ("diff <(sort a) <(sort b)", None, None),
])
def test_the_legitimate_forms_a_stricter_reader_must_still_pass(tmp_path, command, shell, directory):
    assert findings(make_root(tmp_path, shell_step(command, shell, directory), GAP_FILES)) == [], command


@pytest.mark.parametrize("text", [f"pytest==9.2.0 --hash=sha256:{DIGEST}\n",
                                  'pytest==9.2.0 ; python_version >= "3" -i https://index.example/simple\n'])
def test_a_gap_file_with_a_hash_or_an_option_is_refused(tmp_path, text):
    root = make_root(tmp_path, "- run: pip install -r rust/ci/requirements-tests.txt\n",
                     {"rust/ci/requirements-tests.txt": text})
    assert findings(root)


@pytest.mark.parametrize(("where", "refused"), [
    ("step", True), ("job", True), ("workflow", True), ("allowed", False)])
def test_pip_configuration_in_env_is_refused(tmp_path, where, refused):
    key = "PIP_DISABLE_PIP_VERSION_CHECK" if where == "allowed" else "PIP_INDEX_URL"
    step = "      - run: echo hi\n" + (f"        env:\n          {key}: x\n" if where in ("step", "allowed") else "")
    job_env = f"    env:\n      {key}: x\n" if where == "job" else ""
    top = f"env:\n  {key}: x\n" if where == "workflow" else ""
    jobs = top + "jobs:\n  build:\n    runs-on: ubuntu-latest\n" + job_env + "    steps:\n" + step
    assert bool(findings(make_root(tmp_path, "", jobs=jobs))) == refused

# --- other installers and fetches --------------------------------------------

@pytest.mark.parametrize(("command", "why"), [
    ("npx prettier --check .", "`npx`"),
    ("npm install left-pad", "`npm install`"),
    ("cargo install cargo-nextest --locked", "`cargo install`"),
    ("go install example.com/tool@latest", "`go install`"),
    ("git clone https://github.com/owner/repo", "`git clone`"),
    ("uv pip install pyyaml", "`uv pip`"),
    ("pipx run black .", "`pipx`"),
    ("curl -sSf https://example.com/install.sh | sh", "`curl` downloads"),
    ("wget https://example.com/tool.tgz", "`wget` downloads"),
    ("Invoke-WebRequest 'https://example.com/tool.zip' -OutFile x.zip", "`invoke-webrequest` downloads"),
    ("gh release download v1 --pattern x", "`gh release`"),
    ("gh api -X POST repos/o/r/issues -f title=x", "`gh api` with a method"),
    ("gh api repos/o/r/issues -f title=x", "`gh api` with a method"),
    ("git fetch origin master", "`git fetch`"),
    ("docker pull alpine:3.20", "`docker pull`"),
])
def test_a_moving_installer_or_unlisted_fetch_is_refused(tmp_path, command, why):
    found = reasons(make_root(tmp_path, f"- run: |\n    {command}\n"))
    assert len(found) == 1 and why in found[0], found


NEXTEST_STEP = """\
- name: Install pinned nextest in the runner temporary directory
  shell: pwsh
  run: |
    Invoke-WebRequest 'https://get.nexte.st/0.9.146/windows' -OutFile $archive
    {check}
"""


def nextest_root(tmp_path, check: str) -> Path:
    jobs = "jobs:\n  rust:\n    runs-on: ubuntu-latest\n    steps:\n" + textwrap.indent(
        NEXTEST_STEP.format(check=check), "      ")
    return make_root(tmp_path, "", jobs=jobs, name="rust.yml")


def test_a_listed_download_passes_only_with_its_digests_checked(tmp_path):
    windows, linux = pins.NEXTEST_SHA256
    good = (f"if ((Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash -ne '{windows}') {{ throw 'x' }}"
            f"\n    Expand-Archive -LiteralPath $archive -DestinationPath $root  # linux: {linux}")
    assert findings(nextest_root(tmp_path, good), "rust.yml") == []


@pytest.mark.parametrize("check", [
    "Expand-Archive $archive",
    f"# '{pins.NEXTEST_SHA256[0]}' {pins.NEXTEST_SHA256[1]} written but never checked",
    # the digests only in a comment, or the check after the archive is used
    f"Expand-Archive $archive\n    if ((Get-FileHash $archive).Hash -ne '{pins.NEXTEST_SHA256[0]}') {{ throw 'x' }}",
    # a digest FETCHES does not list, or a mismatch that does not stop the step
    f"if ((Get-FileHash $archive).Hash -ne '{'c' * 64}') {{ throw 'x' }}",
    f"if ((Get-FileHash $archive).Hash -ne '{pins.NEXTEST_SHA256[0]}') {{ Write-Warning 'x' }}",
    f"if ((Get-FileHash $archive).Hash -eq '{pins.NEXTEST_SHA256[0]}') {{ throw 'x' }}",
    f"Get-FileHash $other\n    if ((Get-FileHash $other).Hash -ne '{pins.NEXTEST_SHA256[0]}') {{ throw 'x' }}",
])
def test_a_listed_download_without_its_check_is_refused(tmp_path, check):
    [finding] = findings(nextest_root(tmp_path, check), "rust.yml")
    assert "does not check $archive against a sha256" in finding.reason


def test_a_download_in_a_step_fetches_does_not_list_is_refused(tmp_path):
    windows, linux = pins.NEXTEST_SHA256
    steps = NEXTEST_STEP.replace("Install pinned nextest", "Install nextest").format(
        check=f"Get-FileHash $archive '{windows}' '{linux}'")
    jobs = "jobs:\n  rust:\n    runs-on: ubuntu-latest\n    steps:\n" + textwrap.indent(steps, "      ")
    [finding] = findings(make_root(tmp_path, "", jobs=jobs, name="rust.yml"), "rust.yml")
    assert "FETCHES does not list" in finding.reason


def test_a_python_step_that_mentions_pip_is_refused(tmp_path):
    steps = "- shell: python\n  run: |\n    import subprocess\n    subprocess.run(['pip', 'install', 'x'])\n"
    assert "cannot read" in reasons(make_root(tmp_path, steps))[0]


def test_an_unparseable_line_with_pip_is_refused(tmp_path):
    assert "cannot be split" in reasons(make_root(tmp_path, "- run: |\n    pip install 'unclosed\n"))[0]


# --- an unhashed install never replaces a hashed one ---------------------------

def versions_root(tmp_path, job: str, mcp: str, harness: str, *, order=("mcp", "harness"),
                  environment: str = "python") -> Path:
    commands = {
        "mcp": f"{environment} -m pip install --require-hashes --only-binary=:all: -r rust/ci/requirements-mcp.txt",
        "harness": f"{environment if order == ('mcp', 'harness') else 'python'} -m pip install "
                   "-r rust/ci/requirements-harness.txt",
    }
    steps = "".join(f"      - run: '{commands[name]}'\n" for name in order)
    jobs = f"jobs:\n  {job}:\n    runs-on: ubuntu-latest\n    steps:\n" + steps
    return make_root(tmp_path, "", jobs=jobs, name="rust.yml", files={
        "rust/ci/requirements-mcp.txt": f"cryptography=={mcp} --hash=sha256:{DIGEST}\n",
        "rust/ci/requirements-harness.txt": f"cryptography=={harness}\n",
    })


def test_the_one_named_replacement_passes(tmp_path):
    assert findings(versions_root(tmp_path, "stress", "51.0.1", "51.0.0"), "rust.yml") == []


@pytest.mark.parametrize(("job", "mcp", "harness"), [
    ("parity-checks", "51.0.1", "51.0.0"),  # the same pair in another job
    ("stress", "51.0.2", "51.0.0"),  # a third version in the hashed file
    ("stress", "51.0.1", "50.0.2"),  # a third version in the gap file
])
def test_any_other_replacement_is_refused(tmp_path, job, mcp, harness):
    [finding] = findings(versions_root(tmp_path, job, mcp, harness), "rust.yml")
    assert "so the unhashed version replaces it" in finding.reason
    if job == "stress":
        assert "REPLACEMENTS allows only" in finding.reason


def test_a_hashed_install_after_an_unhashed_one_may_change_a_version(tmp_path):
    # The parity shards install the ONNX fixture's older onnxruntime after
    # requirements-harness.txt: the hashed file wins, which is the point.
    root = versions_root(tmp_path, "parity-checks", "51.0.1", "51.0.0", order=("harness", "mcp"))
    assert findings(root, "rust.yml") == []


def test_a_separate_python_environment_is_kept_apart(tmp_path):
    jobs = ("jobs:\n  rust:\n    runs-on: ubuntu-latest\n    steps:\n"
            "      - run: 'python -m pip install --require-hashes --only-binary=:all: -r rust/ci/requirements-mcp.txt'\n"
            "      - shell: pwsh\n        run: '& $python -m pip install -r rust/ci/requirements-harness.txt'\n")
    root = make_root(tmp_path, "", jobs=jobs, name="rust.yml", files={
        "rust/ci/requirements-mcp.txt": f"cryptography==51.0.1 --hash=sha256:{DIGEST}\n",
        "rust/ci/requirements-harness.txt": "cryptography==51.0.0\n"})
    assert findings(root, "rust.yml") == []


def test_a_replacement_no_install_needs_is_reported_stale(tmp_path):
    root = versions_root(tmp_path, "stress", "51.0.0", "51.0.0")
    stale = [finding for finding in pins.check(root) if finding.file == "rust/ci/workflow_pins.py"]
    assert len(stale) == 1 and "no install needs any more" in stale[0].reason


# --- the pin script (no network) ---------------------------------------------

class FakeUpstream(pins.Upstream):
    def __init__(self, refs=None, files=None, latest=None):
        self.refs, self.files, self.newest, self.calls = refs or {}, files or {}, latest or {}, []

    def resolve(self, repository, ref):
        self.calls.append((repository, ref))
        return self.refs[(repository, ref)]

    def hashes(self, name, version):
        return self.files[(pins.canonical(name), version)]

    def latest(self, name):
        return self.newest.get(pins.canonical(name), "0")


def test_requirements_parse_with_continuations_markers_extras_and_comments():
    parsed = pins.parse_requirements(textwrap.dedent(HASHED) + "psycopg[binary]==3.3.9  # trailing\n")
    assert parsed.errors == []
    assert [(r.name, r.extras, r.version, r.marker, len(r.hashes), r.line) for r in parsed.requirements] == [
        ("PyYAML", "", "6.0.4", None, 2, 2),
        ("tzdata", "", "2026.6", 'sys_platform == "win32"', 1, 5),
        ("psycopg", "[binary]", "3.3.9", None, 0, 6),
    ]


@pytest.mark.parametrize("line", ["psycopg>=3.3.8", "pg0-embedded>=0.15.2,<0.16", "-r other.txt",
                                  "--index-url https://example.com", "pyyaml", "-e ."])
def test_a_line_that_pins_no_single_version_is_an_error(line):
    assert pins.parse_requirements(line + "\n").errors


def test_rewriting_one_requirement_keeps_every_other_line():
    text = textwrap.dedent(HASHED)
    new = pins.rewrite_requirements(text, lambda r: pins.Requirement(
        r.name, r.extras, "6.0.5", r.marker, ["c" * 64], r.line, r.start, r.end) if r.key == "pyyaml" else None)
    assert new.splitlines() == ["# a comment", "PyYAML==6.0.5 \\", f"    --hash=sha256:{'c' * 64}",
                                text.splitlines()[4]]


def action_root(tmp_path) -> Path:
    root = make_root(tmp_path, "")
    text = ("on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n"
            f"      - uses: actions/checkout@{SHA} # v4\n"
            "      - uses: actions/cache@v4\n"
            f"      - uses: github/codeql-action/init@{SHA} # v4\n")
    (root / ".github/workflows/ci.yml").write_bytes(text.replace("\n", "\r\n").encode("utf-8"))
    return root


def test_write_moves_one_action_to_what_its_new_ref_resolves_to(tmp_path):
    root = action_root(tmp_path)
    upstream = FakeUpstream({("actions/checkout", "v5"): OTHER_SHA})
    out = io.StringIO()
    assert pins.write_actions(upstream, {"actions/checkout": "v5"}, False, root, out) == 1
    text = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    assert f"actions/checkout@{OTHER_SHA} # v5" in text and "actions/cache@v4" in text
    assert f"github/codeql-action/init@{SHA} # v4" in text
    assert "ci.yml:6:" in out.getvalue()


def test_write_refuses_a_flow_style_step_and_writes_nothing(tmp_path):
    root = action_root(tmp_path)
    flow = (root / ".github/workflows/ci.yml").read_bytes() + b"      - {uses: actions/cache@v4, with: {path: x}}\r\n"
    (root / ".github/workflows/ci.yml").write_bytes(flow)
    upstream = FakeUpstream({("actions/checkout", "v4"): OTHER_SHA, ("actions/cache", "v4"): OTHER_SHA,
                             ("github/codeql-action", "v4"): OTHER_SHA})
    with pytest.raises(RuntimeError, match="not alone on a block-style line"):
        pins.write_actions(upstream, {}, True, root, io.StringIO())
    assert (root / ".github/workflows/ci.yml").read_bytes() == flow


def test_refresh_pins_every_action_and_dereferences_its_comment(tmp_path):
    root = action_root(tmp_path)
    upstream = FakeUpstream({("actions/checkout", "v4"): SHA, ("actions/cache", "v4"): OTHER_SHA,
                             ("github/codeql-action", "v4"): OTHER_SHA})
    assert pins.write_actions(upstream, {}, True, root, io.StringIO()) == 2
    assert findings(root) == []
    assert pins.write_actions(upstream, {}, True, root, io.StringIO()) == 0  # idempotent
    raw = (root / ".github/workflows/ci.yml").read_bytes()
    assert raw.count(b"\r\n") == 8 and b"\r\r" not in raw  # line endings kept


def test_write_requirement_sets_the_version_and_hashes_wherever_it_is_pinned(tmp_path):
    root = make_root(tmp_path, "", {"rust/ci/requirements-a.txt": HASHED,
                                    "rust/ci/requirements-b.txt": f"pyyaml==6.0.4 --hash=sha256:{DIGEST}\n",
                                    "rust/ci/requirements-tests.txt": "PyYAML==6.0.4\n"})
    upstream = FakeUpstream(files={("pyyaml", "6.0.5"): ["c" * 64]})
    assert pins.write_requirements(upstream, {"pyyaml": "6.0.5"}, [], root, io.StringIO()) == 2
    for name in ("a", "b"):
        [pyyaml] = [r for r in pins.parse_requirements(
            (root / f"rust/ci/requirements-{name}.txt").read_text(encoding="utf-8")).requirements if r.key == "pyyaml"]
        assert (pyyaml.version, pyyaml.hashes) == ("6.0.5", ["c" * 64])
    assert (root / "rust/ci/requirements-tests.txt").read_text(encoding="utf-8") == "PyYAML==6.0.4\n"


def test_hash_file_hashes_every_requirement_of_a_new_file(tmp_path):
    root = make_root(tmp_path, "", {"rust/ci/requirements-new.txt": "# new\nhttpx==0.29.0\nidna==3.22 ; python_version < \"4\"\n"})
    upstream = FakeUpstream(files={("httpx", "0.29.0"): [DIGEST], ("idna", "3.22"): [DIGEST, DIGEST_B]})
    path = root / "rust/ci/requirements-new.txt"
    assert pins.write_requirements(upstream, {}, [path], root, io.StringIO()) == 1
    parsed = pins.parse_requirements(path.read_text(encoding="utf-8"))
    assert [(r.name, r.marker, r.hashes) for r in parsed.requirements] == [
        ("httpx", None, [DIGEST]), ("idna", 'python_version < "4"', [DIGEST, DIGEST_B])]
    assert path.read_text(encoding="utf-8").startswith("# new\n")


def test_report_names_moved_refs_changed_hashes_and_newer_versions(tmp_path):
    root = make_root(tmp_path, f"- uses: actions/checkout@{SHA} # v4\n",
                     {"rust/ci/requirements-a.txt": f"pyyaml==6.0.4 --hash=sha256:{DIGEST}\n"})
    upstream = FakeUpstream({("actions/checkout", "v4"): OTHER_SHA}, {("pyyaml", "6.0.4"): [DIGEST_B]},
                            {"pyyaml": "6.0.5"})
    out = io.StringIO()
    assert pins.report(upstream, root, out) == 1
    assert f"MOVED to {OTHER_SHA}" in out.getvalue()
    assert "HASHES DIFFER" in out.getvalue() and "newest is 6.0.5" in out.getvalue()


def test_check_and_report_change_nothing(tmp_path, monkeypatch):
    root = action_root(tmp_path)
    before = (root / ".github/workflows/ci.yml").read_bytes()
    upstream = FakeUpstream({("actions/checkout", "v4"): SHA, ("actions/cache", "v4"): SHA,
                             ("github/codeql-action", "v4"): SHA})
    assert pins.main(["check"], root=root) == 1
    pins.report(upstream, root, io.StringIO())
    assert (root / ".github/workflows/ci.yml").read_bytes() == before


def test_write_with_nothing_to_do_is_refused(tmp_path):
    with pytest.raises(SystemExit):
        pins.main(["write"], upstream=FakeUpstream(), root=tmp_path)
