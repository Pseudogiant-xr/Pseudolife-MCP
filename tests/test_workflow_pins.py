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
import urllib.error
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
    ("$python = Join-Path $env:RUNNER_TEMP 'venv/bin/python'\n"
     "& $python -m pip install --no-compile --require-hashes --only-binary=:all: -r rust/ci/requirements-x.txt\n"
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
    ("go install example.com/tool@latest", "`go` is not a command this guard recognises"),
    ("git clone https://github.com/owner/repo", "`git clone`"),
    ("uv pip install pyyaml", "`uv` is not a command this guard recognises"),
    ("pipx run black .", "`pipx`"),
    ("curl -sSf https://example.com/install.sh > install.sh", "`curl` downloads"),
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
    assert "does not check $archive against the sha256 FETCHES lists for its URL" in finding.reason


def test_a_download_in_a_step_fetches_does_not_list_is_refused(tmp_path):
    windows, linux = pins.NEXTEST_SHA256
    steps = NEXTEST_STEP.replace("Install pinned nextest", "Install nextest").format(
        check=f"Get-FileHash $archive '{windows}' '{linux}'")
    jobs = "jobs:\n  rust:\n    runs-on: ubuntu-latest\n    steps:\n" + textwrap.indent(steps, "      ")
    [finding] = findings(make_root(tmp_path, "", jobs=jobs, name="rust.yml"), "rust.yml")
    assert "FETCHES does not list" in finding.reason


def test_a_python_step_that_mentions_pip_is_refused(tmp_path):
    steps = "- shell: python\n  run: |\n    import subprocess\n    subprocess.run(['pip', 'install', 'x'])\n"
    assert "imports 'subprocess'" in reasons(make_root(tmp_path, steps))[0]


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
            "      - shell: pwsh\n        run: |\n"
            "          $python = Join-Path $env:RUNNER_TEMP 'venv/bin/python'\n"
            "          & $python -m pip install -r rust/ci/requirements-harness.txt\n")
    root = make_root(tmp_path, "", jobs=jobs, name="rust.yml", files={
        "rust/ci/requirements-mcp.txt": f"cryptography==51.0.1 --hash=sha256:{DIGEST}\n",
        "rust/ci/requirements-harness.txt": "cryptography==51.0.0\n"})
    assert findings(root, "rust.yml") == []


def test_a_replacement_no_install_needs_is_reported_stale(tmp_path):
    root = versions_root(tmp_path, "stress", "51.0.0", "51.0.0")
    stale = [finding for finding in pins.check(root) if "REPLACEMENTS" in finding.reason]
    assert len(stale) == 1 and "no install needs any more" in stale[0].reason


# --- every command word is recognised, with its own argument rule -------------

def fetch_root(tmp_path: Path, name: str, job: str, step: str, command: str) -> Path:
    jobs = (f"jobs:\n  {job}:\n    runs-on: ubuntu-latest\n    steps:\n      - name: {step}\n        run: |\n"
            + textwrap.indent(command, "          ") + "\n")
    return make_root(tmp_path, "", jobs=jobs, name=name)


# Forms that run unpinned code, each refused. A command is accepted only by
# name, so an unlisted tool, a listed one hidden behind an option or a
# wrapper, and a shell or interpreter with no script the guard can read all
# fail; so does a variable, a ${{ }} expression or a .NET member naming what
# runs.
@pytest.mark.parametrize(("command", "shell"), [
    # options before a subcommand
    ("git -C vendor clone https://github.com/o/r", None),
    ("git -c protocol.version=2 fetch https://example.com/x.git", None),
    ("git -c url.https://example.com/.insteadOf=https://github.com/ status", None),
    ("git -c 'credential.helper=!sh -c x' status", None),
    ("git --exec-path=/tmp status", None),
    ("cargo +stable install tool", None),
    ("cargo -q install tool", None),
    ("cargo --config 'source.crates-io.replace-with=\"x\"' build --locked", None),
    ("docker -H tcp://example.com:2375 run alpine", None),
    ("gh --repo o/r release download v1", None),
    ("npm --prefix web install left-pad", None),
    ("rustup toolchain install nightly", None),
    ("rustup target add wasm32-unknown-unknown", None),
    # shells and interpreters whose script the guard cannot read
    ("bash -o pipefail -c 'pip install requests'", None),
    ("bash -O extglob -c 'pip install requests'", None),
    ("powershell -NoProfile 'pip install requests'", "pwsh"),
    ("pwsh -CommandWithArgs 'pip install requests'", "pwsh"),
    ("pwsh -NoProfile -Command -", "pwsh"),
    ("cat install.sh | sh", None),
    ("echo 'pip install requests' | bash", None),
    ("cat tool.py | python", None),
    ("python -", None),
    ("sh -s < install.sh", None),
    ("bash <(cat install.sh)", None),
    ("source <(cat env.sh)", None),
    (". <(cat env.sh)", None),
    ("ls | xargs sh", None),
    ("xargs -I{} sh -c 'pip install {}' < list.txt", None),
    ("bash /dev/stdin < install.sh", None),
    ("python -c 'import subprocess; subprocess.run([\"pip\", \"install\", \"x\"])'", None),
    ("python -c 'exec(open(\"x\").read())'", None),
    ("python - <<'EOF'\nimport urllib.request\nEOF", None),
    ("python -m pipdeptree", None),
    ("python -m venv --upgrade-deps .venv", None),
    # ${{ }} expressions Actions puts into the script before it runs
    ("'${{ inputs.tool }}' install x", None),
    ("bash -c '${{ inputs.script }}'", None),
    ("eval '${{ inputs.script }}'", None),
    ("${{ inputs.script }}", None),
    ("& '${{ inputs.tool }}' x", "pwsh"),
    # tools no rule lists, or hidden behind a wrapper or quoting
    ("aria2c https://example.com/tool.tgz", None),
    ("node -e \"fetch('https://example.com/x')\"", None),
    ("deno run https://example.com/x.ts", None),
    ("flock /tmp/lock npx evil-pkg", None),
    ("retry curl https://example.com/x", None),
    ("sudo -u root aria2c https://example.com/x", None),
    ("sudo -i", None),
    ("env -S 'pip install requests'", None),
    ("$'pip' install requests", None),
    ("$'\\x70ip' install requests", None),
    ("Start-Process aria2c", "pwsh"),
    ("[scriptblock]::Create('pip install requests').Invoke()", "pwsh"),
    ("$client = [System.Net.WebClient]::new()", "pwsh"),
    ("$block = { pip install requests }\n$block.Invoke()", "pwsh"),
    ("Get-ChildItem | ForEach-Object -MemberName Invoke", "pwsh"),
    ("tar -xzf x.tgz --to-command='sh -c x'", None),
    # a command named by a variable
    ("$x = 'npx'\n& $x version", "pwsh"),
    ("& $tool rust/ci/a.py", "pwsh"),
    ("$py = Join-Path $env:RUNNER_TEMP 'python'\n$py = 'npx'\n& $py version", "pwsh"),
    ("$py = Join-Path $env:RUNNER_TEMP 'python'\n& $py -c 'print(1)'", "pwsh"),
    ("& $env:OTHER_PYTHON rust/ci/a.py", "pwsh"),
    ("$py = Join-Path $env:HOME 'python'\n& $py rust/ci/a.py", "pwsh"),
    ("& $py rust/ci/a.py\n$py = Join-Path $env:RUNNER_TEMP 'python'", "pwsh"),
    ("TOOL=npx\n$TOOL version", None),
    # substitutions the shell runs inside expanded text, and names that hide a command
    ("cat <<EOF\n$(curl -s https://example.com/x)\nEOF", None),
    ("echo \"${X:-$(curl -s https://example.com/x)}\"", None),
    ("echo $(( $(curl -s https://example.com/x) ))", None),
    ("pip() { echo hidden; }\npip install requests", None),
    ("bash /tmp/install.sh", None),
    ("python /tmp/tool.py", None),
    ("sort --compress-program=gzip big.txt", None),
    # pip settings in any case, and an unscannable script
    ("$env:pip_index_url = 'https://index.example/simple'", "pwsh"),
    ("export pip_index_url=https://index.example/simple", None),
    ("echo 'unclosed", None),
])
def test_every_command_runs_only_by_a_rule_this_guard_reads(tmp_path, command, shell):
    assert findings(make_root(tmp_path, shell_step(command, shell), GAP_FILES)), command


# The near misses: legitimate forms the command rules must keep passing.
@pytest.mark.parametrize(("command", "shell"), [
    ("git -C rust status --porcelain", None),
    ("git --no-pager diff --name-only HEAD", None),
    ("cargo +stable build --locked", None),
    ("cargo -q build --locked", None),
    ("bash -o pipefail -c 'echo ok'", None),
    ("bash -e ops/ci_tests.sh", None),
    ("bash ops/ci_tests.sh", None),
    ("sh -c 'echo \"$1\"' sh x", None),
    ("pwsh -NoProfile -File ops/x.ps1", "pwsh"),
    ("powershell -NoProfile -Command 'Write-Host ok'", "pwsh"),
    ("source ops/env.sh", None),
    ("which pip", None),
    ("command -v pip", None),
    ("Get-Command pip -ErrorAction SilentlyContinue", "pwsh"),
    ("grep -n pip requirements.txt", None),
    ("pip cache purge", None),
    ("pip uninstall -y foo", None),
    ("pip hash dist/x.whl", None),
    ("python ops/pip_report.py", None),
    ("python -m venv --system-site-packages .venv", None),
    ("python -m rust.ci.docs_scope ci", None),
    ("python -c 'import shutil; print(shutil.disk_usage(\".\").free)'", None),
    ("python - <<'EOF'\nimport sys\nprint(sys.executable)\nEOF", None),
    ("rustup toolchain list", None),
    ("rustup toolchain uninstall 1.80.0", None),
    ("cleanup() {\n  rm -rf out\n}\ntrap cleanup EXIT", None),
    ("case \"$EVENT\" in\n  push) echo p ;;\n  *) exit 0 ;;\nesac", None),
    ("for tag in 18 19; do echo \"$tag\"; done", None),
    ("$week = [System.Globalization.ISOWeek]::GetWeekOfYear([DateTime]::UtcNow)", "pwsh"),
    ("$py = Join-Path $env:RUNNER_TEMP 'venv'\n$python = Join-Path $py $(if ($IsWindows) { 'Scripts/python.exe' } else { 'bin/python' })\n& $python rust/ci/a.py", "pwsh"),
    ("$binary = Join-Path $env:GITHUB_WORKSPACE ('rust/target/debug/pseudolife-stdio' + $(if ($IsWindows) { '.exe' } else { '' }))\n& $binary version", "pwsh"),
    ("rust/target/release/pseudolife-stdio --version", None),
    ("tar -xzf x.tgz -C out", None),
    ("$env:PIP_DISABLE_PIP_VERSION_CHECK = '1'", "pwsh"),
    ("cat <<EOF\nhome $HOME, $(date)\nEOF", None),
    ("echo \"${LEG:-both}\"", None),
    ("echo $(( 1 + 2 ))", None),
    ("grep -rn --exclude-dir=scripts pip .", None),
    (". ops/env.sh", None),
])
def test_the_command_rules_keep_the_legitimate_forms(tmp_path, command, shell):
    assert findings(make_root(tmp_path, shell_step(command, shell), GAP_FILES)) == [], command


@pytest.mark.parametrize(("name", "job", "step", "command", "refused"), [
    ("ci.yml", "scope", "Classify the change", "git fetch --no-tags --depth=1 origin refs/heads/master", False),
    ("ci.yml", "scope", "Classify the change", "git fetch https://example.com/x.git", True),
    ("ci.yml", "scope", "Classify the change", "git fetch --upload-pack=x origin", True),
    ("hosted-acceptance.yml", "acceptance", "Fetch observation tooling anonymously",
     'git -c credential.helper= fetch --quiet --depth=1 "https://github.com/${GITHUB_REPOSITORY}.git" "$GITHUB_SHA"',
     False),
    ("hosted-acceptance.yml", "acceptance", "Fetch observation tooling anonymously",
     'git -c credential.helper= fetch --quiet https://example.com/x.git', True),
    ("release.yml", "images", "Check the pg image keeps the banks' collation libraries",
     'candidate="ghcr.io/${OWNER_LC}/pseudolife-pg@${DIGEST}"\ndocker pull "$candidate"', False),
    ("release.yml", "images", "Check the pg image keeps the banks' collation libraries",
     "docker pull example.com/x:latest", True),
    ("release.yml", "images", "Check the pg image keeps the banks' collation libraries",
     'image="ghcr.io/${OWNER_LC}/pseudolife-pg:18"\nimage=example.com/x\ndocker pull "$image"', True),
    ("release.yml", "images", "Check the pg image keeps the banks' collation libraries",
     'docker pull "$UNSET_IMAGE"', True),
])
def test_a_listed_fetch_reads_only_the_source_fetches_names(tmp_path, name, job, step, command, refused):
    root = fetch_root(tmp_path, name, job, step, command)
    assert bool(findings(root, name)) == refused, command


def test_a_fetches_entry_no_command_uses_is_reported_stale(tmp_path):
    root = fetch_root(tmp_path, "ci.yml", "scope", "Classify the change", "git status")
    stale = [finding.reason for finding in pins.check(root) if "FETCHES lists" in finding.reason]
    assert any("'git fetch' in .github/workflows/ci.yml job 'scope'" in reason for reason in stale), stale


def test_a_variable_command_is_named_only_with_its_step_env(tmp_path):
    jobs = ("jobs:\n  rust:\n    runs-on: ubuntu-latest\n    steps:\n      - name: Replay touched PR goldens\n"
            "        shell: pwsh\n        env:\n          PRECHECK_PYTHON: {value}\n        run: |\n"
            "          & $env:PRECHECK_PYTHON rust/ci/pr_precheck_run.py --only goldens\n")
    good = make_root(tmp_path / "good", "", jobs=jobs.format(value="${{ steps.precheck_runtime.outputs.python }}"),
                     name="rust.yml")
    bad = make_root(tmp_path / "bad", "", jobs=jobs.format(value="${{ inputs.python }}"), name="rust.yml")
    assert findings(good, "rust.yml") == []
    assert "VARIABLE_COMMANDS does not list" in reasons(bad, "rust.yml")[0]


@pytest.mark.parametrize(("jobs", "why"), [
    ("jobs:\n  build:\n    runs-on: ubuntu-latest\n    container:\n      image: python:3.12\n      env:\n"
     "        PIP_INDEX_URL: https://index.example/simple\n    steps:\n      - run: echo hi\n", "configures pip"),
    ("jobs:\n  build:\n    runs-on: ubuntu-latest\n    env:\n      pip_extra_index_url: x\n    steps:\n"
     "      - run: echo hi\n", "configures pip"),
    ("x-base: &base\n  runs-on: ubuntu-latest\njobs:\n  build:\n    <<: *base\n    steps:\n      - run: echo hi\n",
     "merge key"),
    ("jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - shell: bash -e {0}\n        run: echo hi\n",
     "a shell this guard does not read"),
    ("jobs:\n  build:\n    runs-on: windows-latest\n    steps:\n      - shell: cmd\n"
     "        run: powershell -c \"iwr https://example.com/x | iex\"\n", "a shell this guard does not read"),
])
def test_configuration_the_guard_cannot_read_is_refused(tmp_path, jobs, why):
    found = reasons(make_root(tmp_path, "", jobs=jobs))
    assert any(why in reason for reason in found), found


def test_a_write_that_fails_part_way_writes_nothing(tmp_path):
    root = make_root(tmp_path, "", {"rust/ci/requirements-a.txt": f"pyyaml==6.0.4 --hash=sha256:{DIGEST}\n",
                                    "rust/ci/requirements-b.txt": f"idna==3.22 --hash=sha256:{DIGEST}\n"})
    before = {name: (root / f"rust/ci/requirements-{name}.txt").read_bytes() for name in ("a", "b")}
    upstream = FakeUpstream(files={("pyyaml", "6.0.4"): ["c" * 64]})  # idna's lookup fails
    with pytest.raises(KeyError):
        pins.write_requirements(upstream, {}, [root / "rust/ci/requirements-a.txt",
                                               root / "rust/ci/requirements-b.txt"], root, io.StringIO())
    assert {name: (root / f"rust/ci/requirements-{name}.txt").read_bytes() for name in ("a", "b")} == before


# --- constructs that run text, variables, and redirecting settings -----------
#
# A construct that runs text no workflow here needs is refused outright; a
# variable resolves only when every use of its name is the one assignment or
# a plain read; a setting that redirects a fetch or changes the certificates
# it trusts is refused wherever it is set.

EVIL_PYTHON = "C:/evil/python.exe"  # ends in python.exe, so only the resolver can refuse it
PY = "$py = Join-Path $env:RUNNER_TEMP 'venv/bin/python'\n"


@pytest.mark.parametrize(("command", "shell", "why"), [
    # text run as PowerShell, read from a pipe or an argument
    ("'pip install requests' | iex", "pwsh", "`iex` runs text as PowerShell"),
    ("iex -Command 'pip install requests'", "pwsh", "`iex` runs text as PowerShell"),
    ("Invoke-Expression 'Write-Host ok'", "pwsh", "`invoke-expression` runs text as PowerShell"),
    # input appended to a command
    ("echo rust/ci/requirements-x.txt | xargs pip install -r", None, "`xargs` adds the words it reads"),
    ("echo https://example.com/x.git | xargs git fetch", None, "`xargs` adds the words it reads"),
    ("printf '%s\\n' a b | xargs -I{} echo {}", None, "`xargs` adds the words it reads"),
    ("pseudolife-mcp lease check full-suite -- pip install requests", None, "runs the command after `--`"),
    # a variable written in a form other than the one plain assignment
    (PY + f"${{py}} = '{EVIL_PYTHON}'\n& $py --version", "pwsh", "${py}"),
    (PY + f"${{script:py}} = '{EVIL_PYTHON}'\n& $py --version", "pwsh", "${script:py}"),
    (PY + f"$script:py = '{EVIL_PYTHON}'\n& $py --version", "pwsh", "$script:py"),
    (PY + f"Write-Output '{EVIL_PYTHON}' -OutVariable +py\n& $py --version", "pwsh", "`+py`"),
    (PY + f"Write-Output '{EVIL_PYTHON}' -ov py\n& $py --version", "pwsh", "`py`"),
    (PY + f"Write-Output '{EVIL_PYTHON}' -OutVariable:py\n& $py --version", "pwsh", "`-OutVariable:py`"),
    (PY + "[void][int]::TryParse('1', [ref]$py)\n& $py --version", "pwsh", "writes or scopes $py"),
    (PY + f"Set-Variable -Name py -Value '{EVIL_PYTHON}'\n& $py --version", "pwsh", "`py`"),
    (PY + f"if ($IsWindows) {{ $py = '{EVIL_PYTHON}' }}\n& $py --version", "pwsh", "assigned 2 times"),
    (PY + "$py += '3'\n& $py --version", "pwsh", "assigned"),
    ("$py = Join-Path $env:RUNNER_TEMP 'venv/bin/python'; & $py --version", "pwsh", "not on a line of its own"),
])
def test_a_construct_that_runs_text_or_rewrites_a_variable_is_refused(tmp_path, command, shell, why):
    found = reasons(make_root(tmp_path, shell_step(command, shell), GAP_FILES))
    assert any(why in reason for reason in found), (command, found)


IMAGES = ("release.yml", "images", "Check the pg image keeps the banks' collation libraries")
CANDIDATE = 'candidate="ghcr.io/${OWNER_LC}/pseudolife-pg@${DIGEST}"\n'


@pytest.mark.parametrize("command", [
    CANDIDATE + "export candidate=example.com/x\ndocker pull \"$candidate\"",
    CANDIDATE + "declare candidate=example.com/x\ndocker pull \"$candidate\"",
    CANDIDATE + "read -r candidate <<< example.com/x\ndocker pull \"$candidate\"",
    CANDIDATE + "readonly candidate=example.com/x\ndocker pull \"$candidate\"",
    CANDIDATE + "local candidate=example.com/x\ndocker pull \"$candidate\"",
    CANDIDATE + "printf -v candidate '%s' example.com/x\ndocker pull \"$candidate\"",
    CANDIDATE + "mapfile -t candidate < images.txt\ndocker pull \"$candidate\"",
    CANDIDATE + ": \"${candidate:=example.com/x}\"\ndocker pull \"$candidate\"",
    CANDIDATE + "unset candidate\ndocker pull \"$candidate\"",
    CANDIDATE + "for candidate in example.com/x; do :; done\ndocker pull \"$candidate\"",
    CANDIDATE + "candidate=example.com/x true\ndocker pull \"$candidate\"",
])
def test_a_fetch_source_written_in_any_other_form_is_unresolved(tmp_path, command):
    found = reasons(fetch_root(tmp_path, *IMAGES, command), IMAGES[0])
    assert any("candidate" in reason and "docker pull" in reason for reason in found), (command, found)


def test_the_live_fetch_sources_and_variable_commands_still_resolve(tmp_path):
    live = (CANDIDATE + 'previous="ghcr.io/${OWNER_LC}/pseudolife-pg:18"\ndocker pull "$candidate"\n'
            'docker pull "$previous"\npython3 rust/ci/pg_image_identity.py check "$candidate" "$previous"')
    assert findings(fetch_root(tmp_path / "images", *IMAGES, live), IMAGES[0]) == []
    runtime = ("$runtime = Join-Path $env:RUNNER_TEMP 'pr-precheck-runtime'\n"
               "python -m venv --system-site-packages $runtime\n"
               "$python = Join-Path $runtime $(if ($IsWindows) { 'Scripts/python.exe' } else { 'bin/python' })\n"
               "& $python -m pip install --no-compile -r rust/ci/requirements-tests.txt\n"
               "\"python=$python\" | Out-File -FilePath $env:GITHUB_OUTPUT -Encoding utf8 -Append\n")
    assert findings(make_root(tmp_path / "runtime", shell_step(runtime, "pwsh"), GAP_FILES)) == []
    binary = ("$binary = Join-Path $env:GITHUB_WORKSPACE ('rust/target/debug/pseudolife-stdio' + "
              "$(if ($IsWindows) { '.exe' } else { '' }))\n& $binary version\n"
              "\"PSEUDOLIFE_NATIVE_TEST_BINARY=$binary\" | Out-File -FilePath $env:GITHUB_ENV -Encoding utf8 -Append\n")
    assert findings(make_root(tmp_path / "binary", shell_step(binary, "pwsh"), GAP_FILES)) == []
    lease = "$lease = 'full-suite'\n$report = pseudolife-mcp lease check --json $lease\n"
    assert findings(make_root(tmp_path / "lease", shell_step(lease, "pwsh"), GAP_FILES)) == []


def test_a_keyed_variable_command_the_script_reassigns_is_refused(tmp_path):
    jobs = ("jobs:\n  rust:\n    runs-on: ubuntu-latest\n    steps:\n      - name: Replay touched PR goldens\n"
            "        shell: pwsh\n        env:\n          PRECHECK_PYTHON: ${{ steps.precheck_runtime.outputs.python }}\n"
            f"        run: |\n          {{write}}\n"
            "          & $env:PRECHECK_PYTHON rust/ci/pr_precheck_run.py --only goldens\n")
    for write in (f"$env:PRECHECK_PYTHON = '{EVIL_PYTHON}'", f"Set-Item env:PRECHECK_PYTHON '{EVIL_PYTHON}'",
                  f"${{env:PRECHECK_PYTHON}} = '{EVIL_PYTHON}'"):
        root = make_root(tmp_path / str(len(write)), "", jobs=jobs.replace("{write}", write), name="rust.yml")
        found = reasons(root, "rust.yml")
        assert any("PRECHECK_PYTHON" in reason for reason in found), (write, found)


REDIRECTING = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "ALL_PROXY", "all_proxy", "SSL_CERT_FILE", "SSL_CERT_DIR",
               "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS", "GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0",
               "GIT_CONFIG_VALUE_0", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_PARAMETERS",
               "GIT_SSL_CAINFO", "GIT_SSL_NO_VERIFY", "GIT_PROXY_COMMAND", "GIT_SSH_COMMAND",
               "NODE_TLS_REJECT_UNAUTHORIZED", "npm_config_registry", "CARGO_HTTP_CAINFO",
               "CARGO_REGISTRIES_X_INDEX"]


@pytest.mark.parametrize("name", REDIRECTING)
@pytest.mark.parametrize("form", [
    ("export {name}=x", None),
    ("{name}=x git status", None),
    ("env {name}=x git status", None),
    ('echo "{name}=x" >> "$GITHUB_ENV"', None),
    ("$env:{name} = 'x'", "pwsh"),
    ("\"{name}=x\" | Out-File -FilePath $env:GITHUB_ENV -Append", "pwsh"),
])
def test_a_setting_that_redirects_a_fetch_is_refused_wherever_a_script_sets_it(tmp_path, name, form):
    command, shell = form
    found = reasons(make_root(tmp_path, shell_step(command.format(name=name), shell), GAP_FILES))
    assert any("redirect" in reason for reason in found), (name, command, found)


@pytest.mark.parametrize("level", ["workflow", "job", "step", "container"])
def test_a_setting_that_redirects_a_fetch_is_refused_in_any_env_block(tmp_path, level):
    env = "env:\n  HTTPS_PROXY: http://proxy.example:3128\n"
    step = "- run: echo hi\n" + (textwrap.indent(env, "  ") if level == "step" else "")
    jobs = ("jobs:\n  build:\n    runs-on: ubuntu-latest\n"
            + (textwrap.indent(env, "    ") if level == "job" else "")
            + ("    container:\n      image: python:3.12\n" + textwrap.indent(env, "      ") if level == "container"
               else "")
            + "    steps:\n" + textwrap.indent(step, "      "))
    if level == "workflow":
        jobs = env + jobs
    found = reasons(make_root(tmp_path, "", jobs=jobs))
    assert any("redirect" in reason for reason in found), (level, found)


@pytest.mark.parametrize(("command", "shell"), [
    ("GIT_TERMINAL_PROMPT=0 git status", None),
    ("export NO_PROXY=localhost", None),
    ("grep -n HTTPS_PROXY docs/dev/ci-budget.md", None),
    ('echo "${HOME}"', None),
    ("python -m venv --system-site-packages venv", None),
])
def test_the_near_misses_of_redirecting_settings_pass(tmp_path, command, shell):
    assert findings(make_root(tmp_path, shell_step(command, shell), GAP_FILES)) == [], command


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


# --- container images ----------------------------------------------------------
#
# Synthetic pins are built from DIGEST at run time, so no line of this file is
# a pin `report` or `write --refresh-images` would read.

PINNED = f"python:3.12-slim@sha256:{DIGEST}"
PINNED_B = f"debian:trixie-slim@sha256:{DIGEST_B}"
OWN = "ghcr.io/pseudogiant-xr/pseudolife-daemon:0.23.0"


def dockerfile_reasons(text: str) -> list[str]:
    return [finding.reason for finding in pins.check_dockerfile(textwrap.dedent(text), "Dockerfile")]


@pytest.mark.parametrize("text", [
    f"FROM {PINNED}\n",
    f"FROM {PINNED} AS builder\nFROM scratch\nCOPY --from=builder /a /a\n",
    f"FROM --platform=$BUILDPLATFORM {PINNED} AS build\nFROM build\nCOPY --from=0 /a /a\n",
    f"FROM {PINNED} as Fetch\nFROM {PINNED_B}\nCOPY --from=fetch /a /a\nRUN --mount=type=cache,target=/c true\n",
    f"FROM docker.io/library/{PINNED}\n",
    f"FROM {OWN}\n",
    f"# syntax=docker/dockerfile:1.7@sha256:{DIGEST}\nFROM {PINNED}\n",
    f"# a comment\n# syntax=docker/dockerfile:1\nFROM {PINNED}\n",  # a directive after a comment is a comment
    f"ARG BASE={PINNED}\nFROM ${{BASE}}\n",
    f"ARG BASE={PINNED}\nFROM $BASE AS base\nRUN --mount=type=bind,from=base,target=/b true\n",
    # The mirror-runner's form: this repository's own image and a local build.
    f"ARG PYTHON_IMAGE={OWN}\nARG RUST_IMAGE=pseudolife-daemon-rust:checkout\nFROM ${{RUST_IMAGE}} AS rust\n"
    "FROM ${PYTHON_IMAGE}\nCOPY --from=rust /a /a\n",
    f"FROM {PINNED}\nRUN echo FROM debian && \\\n    echo done\n",
    f"from {PINNED}\ncopy --from=0 /a /a\n",
])
def test_a_dockerfile_that_names_only_pinned_or_local_images_passes(text):
    assert dockerfile_reasons(text) == []


@pytest.mark.parametrize(("text", "why"), [
    ("FROM python:3.12-slim\n", "its tag can move"),
    ("FROM debian\n", "its tag can move"),
    (f"FROM python@sha256:{DIGEST}\n", "without the tag"),
    (f"FROM python:3.12@sha256:{DIGEST[:12]}\n", "without the tag"),
    (f"FROM {PINNED}\nCOPY --from=python:3.12 /a /a\n", "`COPY --from=` `python:3.12`"),
    (f"FROM {PINNED}\nADD --from=alpine:3 /a /a\n", "`ADD --from=`"),
    (f"FROM {PINNED}\nRUN --mount=type=bind,from=alpine:3,target=/a true\n", "a `RUN --mount` source"),
    ("ARG BASE=python:3.12\nFROM ${BASE}\n", "ARG BASE's default"),
    ("ARG BASE\nFROM ${BASE}\n", "has no default"),
    ("FROM ${BASE}\n", "declared before no FROM"),
    (f"FROM {PINNED}\nARG LATE={PINNED}\nFROM ${{LATE}}\n", "declared before no FROM"),
    (f"ARG TAG=3.12\nFROM python:${{TAG}}@sha256:{DIGEST}\n", "a variable names it"),
    ("# syntax=docker/dockerfile:1\nFROM scratch\n", "`# syntax=` frontend"),
    ("# escape=`\nFROM scratch\n", "`# escape=`"),
    (f"FROM --pull=always {PINNED}\n", "an option this guard does not read"),
    (f"FROM {PINNED} AS a b\n", "not a FROM this guard reads"),
    (f"FROM {PINNED}\nONBUILD RUN true\n", "ONBUILD"),
    (f"FROM {PINNED}\nFROM \\\n  python:3.12\n", "its tag can move"),
])
def test_a_dockerfile_image_this_guard_does_not_recognise_as_pinned_is_refused(text, why):
    found = dockerfile_reasons(text)
    assert any(why in reason for reason in found), found


def test_every_tracked_dockerfile_is_read_except_a_dated_record(tmp_path):
    root = make_root(tmp_path, "", {"ops/Dockerfile.app": "FROM python:3.12\n",
                                    "ops/app.Containerfile": "FROM debian:trixie\n",
                                    "ops/Dockerfile.ok": f"FROM {PINNED}\n",
                                    "ops/notes.md": "FROM python:3.12 is not a Dockerfile line here\n"})
    found = pins.check_dockerfiles(root)
    assert {(finding.file, "its tag can move" in finding.reason) for finding in found
            if "DOCKERFILE_RECORDS" not in finding.reason} == {("ops/Dockerfile.app", True),
                                                               ("ops/app.Containerfile", True)}
    # The real record is not in this temporary tree, so it is reported stale.
    assert any("DOCKERFILE_RECORDS lists" in finding.reason for finding in found)


def test_every_real_dockerfile_passes_and_the_dated_record_is_still_in_the_tree():
    assert pins.check_dockerfiles() == []
    for path in pins.DOCKERFILE_RECORDS:
        assert (pins.ROOT / path).is_file(), path


def image_job(body: str, steps: str = "      - run: echo hi\n") -> str:
    return "jobs:\n  build:\n    runs-on: ubuntu-latest\n" + body + "    steps:\n" + steps


@pytest.mark.parametrize(("body", "refused"), [
    (f"    services:\n      postgres:\n        image: {PINNED}\n", False),
    (f"    container: {PINNED}\n", False),
    (f"    container:\n      image: {OWN}\n", False),
    ("    services:\n      postgres:\n        image: pgvector/pgvector:pg18\n", "its tag can move"),
    ("    container: python:3.12\n", "its tag can move"),
    ("    container:\n      image: python:3.12\n", "its tag can move"),
    ("    container:\n      image: ${{ matrix.image }}\n", "a ${{ }} expression names it"),
    (f"    services:\n      postgres:\n        image: postgres@sha256:{DIGEST}\n", "without the tag it was pinned from"),
])
def test_a_job_container_or_service_names_its_image_by_tag_and_digest(tmp_path, body, refused):
    found = reasons(make_root(tmp_path, "", jobs=image_job(body)))
    if refused is False:
        assert found == [], found
    else:
        assert any(refused in reason for reason in found), found


BUILDX = f"docker/setup-buildx-action@{SHA} # v3"
QEMU = f"docker/setup-qemu-action@{SHA} # v3"


@pytest.mark.parametrize(("step", "refused"), [
    (f"      - uses: {BUILDX}\n        with:\n          driver-opts: image=moby/buildkit:buildx-stable-1@sha256:{DIGEST}\n",
     False),
    (f"      - uses: {BUILDX}\n        with:\n          driver-opts: |\n            network=host\n"
     f"            image=moby/buildkit:v0.35.2@sha256:{DIGEST}\n", False),
    (f"      - uses: {BUILDX}\n        with:\n          driver: docker\n", False),
    (f"      - uses: {BUILDX}\n", "starts the image its own default names"),
    (f"      - uses: {BUILDX}\n        with:\n          driver-opts: network=host\n",
     "starts the image its own default names"),
    (f"      - uses: {BUILDX}\n        with:\n          driver-opts: image=moby/buildkit:buildx-stable-1\n",
     "its tag can move"),
    (f"      - uses: {QEMU}\n", "starts the image its own default names"),
    (f"      - uses: {QEMU}\n        with:\n          image: tonistiigi/binfmt@sha256:{DIGEST}\n",
     "without the tag it was pinned from"),
    (f"      - uses: {QEMU}\n        with:\n          image: tonistiigi/binfmt:qemu-v9@sha256:{DIGEST}\n", False),
])
def test_an_action_that_starts_an_image_is_given_one_pinned_by_digest(tmp_path, step, refused):
    found = reasons(make_root(tmp_path, "", jobs=image_job("", step)))
    if refused is False:
        assert found == [], found
    else:
        assert any(refused in reason for reason in found), found


IMAGE_COMPOSE = {
    "ops/compose.yml": f"services:\n  db:\n    image: {PINNED}\n  app:\n    build: .\n    image: app:local\n",
    "ops/compose-bad.yml": "services:\n  db:\n    image: postgres:18\n",
    "ops/compose-var.yml": "services:\n  db:\n    image: ${DB_IMAGE:-postgres:18}\n",
    "ops/Dockerfile.base": f"ARG BASE={PINNED}\nFROM ${{BASE}}\n",
    "ops/Dockerfile": f"FROM {PINNED}\n",
}


@pytest.mark.parametrize("script", [
    f"docker run --rm {PINNED} python -V",
    f"docker run --rm --init --network none --user 1:1 --cap-drop ALL --env HOME=/ --entrypoint pg_dump {PINNED} --version",
    "docker build -t app:prep -f ops/Dockerfile.base ops\ndocker run --rm app:prep --help",
    f"docker run --rm {OWN} version",
    'docker run --rm "ghcr.io/${OWNER_LC}/pseudolife-pg:18-${VERSION}" true',
    f'image="{PINNED}"\ndocker run --rm "$image" true',
    "docker compose -f ops/compose.yml up --build --wait",
    "docker compose -f ops/compose-bad.yml down",
    "docker compose -p x -f ops/compose-bad.yml logs",
    'docker build -t app:local -f ops/Dockerfile ops\n'
    'compose() {\n  docker compose -p x -f ops/compose.yml -f "$RUNNER_TEMP/extra.yml" "$@"\n}\ncompose up',
    f"docker build --build-arg BASE={PINNED} --build-arg GIT_SHA=\"$GITHUB_SHA\" -f ops/Dockerfile.base ops",
    "docker build --progress=plain -f ops/Dockerfile.base -t app:prep .",
    f"docker buildx create --driver-opt image=moby/buildkit:v0.35.2@sha256:{DIGEST} --use",
    "docker buildx create --driver docker",
    'docker buildx imagetools inspect "ghcr.io/${OWNER_LC}/pseudolife-daemon-rust:${VERSION}"',
    'docker buildx imagetools create -t "ghcr.io/${OWNER_LC}/pseudolife-pg:18" "ghcr.io/${OWNER_LC}/pseudolife-pg@${DIGEST}"',
    "docker image ls",
    "docker images",
    "docker ps -a",
])
def test_a_docker_command_that_starts_only_pinned_local_or_own_images_passes(tmp_path, script):
    assert reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n", IMAGE_COMPOSE)) == []


@pytest.mark.parametrize(("script", "why"), [
    ("docker run --rm python:3.12 python -V", "its tag can move"),
    ("docker run --rm --privileged python:3.12 true", "an option this guard does not read"),
    ('docker run --rm "$IMAGE" true', "cannot resolve"),
    ('image="python:3.12"\ndocker run --rm "$image" true', "its tag can move"),
    ("docker run --rm app:prep true", "its tag can move"),  # nothing built it
    ("docker run --rm ${{ matrix.image }} true", "expression"),
    ("docker image pull python:3.12", "FETCHES does not list"),
    ("docker compose -f ops/compose-bad.yml up", "its tag can move"),
    ("docker compose -f ops/compose-bad.yml run --rm db true", "its tag can move"),
    ("docker compose -f ops/compose-var.yml up", "a variable names it"),
    ("docker compose up", "does not name"),
    ("docker compose -f ops/missing.yml up", "a file the checkout does not have"),
    ("docker compose --context x -f ops/compose.yml up", "an option this guard does not read"),
    ("docker build --build-arg BASE=python:3.12 -f ops/Dockerfile.base ops", "chooses the image ARG BASE"),
    ('docker build --build-arg BASE="$X" -f ops/Dockerfile.base ops', "chooses the image ARG BASE"),
    ("docker build --cache-from=type=registry,ref=x -f ops/Dockerfile.base ops", "an option this guard does not read"),
    ('docker build -t "$TAG" ops', "a name this guard cannot read"),
    ("docker buildx create --use", "default BuildKit image"),
    ("docker buildx create --driver-opt image=moby/buildkit:latest", "its tag can move"),
    ("docker buildx imagetools create -t x/y:1 python:3.12", "its tag can move"),
    ("docker buildx bake", "not a subcommand this guard reads"),
    ("docker image push x", "not a subcommand this guard reads"),
])
def test_a_docker_command_that_starts_an_image_this_guard_does_not_recognise_is_refused(tmp_path, script, why):
    found = reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n", IMAGE_COMPOSE))
    assert any(why in reason for reason in found), found


def test_an_image_built_in_an_earlier_step_of_the_job_may_run_and_one_from_another_job_may_not(tmp_path):
    jobs = ("jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n"
            "      - run: docker build -t app:prep -f ops/Dockerfile.base ops\n"
            "      - run: docker run --rm app:prep true\n"
            "  other:\n    runs-on: ubuntu-latest\n    steps:\n"
            "      - run: docker run --rm app:prep true\n")
    found = findings(make_root(tmp_path, "", IMAGE_COMPOSE, jobs=jobs))
    assert [(finding.line, "its tag can move" in finding.reason) for finding in found] == [(11, True)], found


def test_an_image_run_before_the_step_that_builds_it_is_refused(tmp_path):
    script = "docker run --rm app:prep true\ndocker build -t app:prep -f ops/Dockerfile.base ops"
    found = reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n", IMAGE_COMPOSE))
    assert any("its tag can move" in reason for reason in found), found


# --- image pins: report and write (no network) ------------------------------------

class FakeRegistry(FakeUpstream):
    def __init__(self, images=None, **kwargs):
        super().__init__(**kwargs)
        self.images, self.image_calls = images or {}, []

    def image_digest(self, name, tag):
        self.image_calls.append((name, tag))
        return self.images[(name, tag)]


INDEX = "application/vnd.oci.image.index.v1+json"
LIST = "application/vnd.docker.distribution.manifest.list.v2+json"
SINGLE = "application/vnd.oci.image.manifest.v1+json"
DIGEST_C = "c" * 64


def image_root(tmp_path) -> Path:
    root = make_root(tmp_path, "", {
        "ops/Dockerfile.a": f"FROM {PINNED} AS a\nFROM {PINNED_B}\n",
        "ops/compose.yml": f"services:\n  db:\n    image: {PINNED}\n",
        "notes.md": "no pin here: python:3.12-slim\n",
    }, jobs=image_job("", f"      - uses: {BUILDX}\n        with:\n          driver-opts: "
                          f"image=moby/buildkit:buildx-stable-1@sha256:{DIGEST}\n"))
    # CRLF on every platform, to show a rewrite keeps a file's line endings.
    (root / "ops/Dockerfile.a").write_bytes(f"FROM {PINNED} AS a\r\nFROM {PINNED_B}\r\n".encode())
    return root


def test_image_pins_lists_every_tag_and_digest_reference_in_the_tree(tmp_path):
    root = image_root(tmp_path)
    found = sorted((pin.file, pin.line, pin.name, pin.tag, pin.digest) for pin in pins.image_pins(root))
    assert found == [
        (".github/workflows/ci.yml", 8, "moby/buildkit", "buildx-stable-1", DIGEST),
        ("ops/Dockerfile.a", 1, "python", "3.12-slim", DIGEST),
        ("ops/Dockerfile.a", 2, "debian", "trixie-slim", DIGEST_B),
        ("ops/compose.yml", 3, "python", "3.12-slim", DIGEST),
    ]


def test_image_pins_skip_the_guards_own_tests(tmp_path):
    root = make_root(tmp_path, "", {"tests/test_workflow_pins.py": f"X = '{PINNED}'\n",
                                    "tests/test_image_supply_chain_pins.py": f"X = '{PINNED}'\n",
                                    "tests/test_other.py": f"X = '{PINNED}'\n"})
    assert [pin.file for pin in pins.image_pins(root)] == ["tests/test_other.py"]


def test_report_shows_every_image_pin_beside_what_its_tag_names_now(tmp_path):
    root = image_root(tmp_path)
    upstream = FakeRegistry({("python", "3.12-slim"): (DIGEST, INDEX), ("debian", "trixie-slim"): (DIGEST_C, LIST),
                             ("moby/buildkit", "buildx-stable-1"): (DIGEST, SINGLE)},
                            refs={("docker/setup-buildx-action", "v3"): SHA})
    out = io.StringIO()
    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    assert pins.report(upstream, root, out) == 1
    lines = [line for line in out.getvalue().splitlines() if line.startswith("image")]
    assert len(lines) == 4, lines
    assert any("ops/Dockerfile.a:1  python:3.12-slim" in line and line.endswith("same") for line in lines), lines
    assert any("ops/Dockerfile.a:2  debian:trixie-slim" in line and f"MOVED to sha256:{DIGEST_C}" in line
               for line in lines), lines
    assert any("moby/buildkit:buildx-stable-1" in line and "NOT A MULTI-PLATFORM INDEX" in line for line in lines)
    assert sorted(upstream.image_calls) == [("debian", "trixie-slim"), ("moby/buildkit", "buildx-stable-1"),
                                            ("python", "3.12-slim")]  # each tag resolved once
    assert {path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before


def test_report_is_quiet_when_every_image_tag_still_names_its_pin(tmp_path):
    root = make_root(tmp_path, "", {"ops/Dockerfile.a": f"FROM {PINNED}\n"})
    assert pins.report(FakeRegistry({("python", "3.12-slim"): (DIGEST, INDEX)}), root, io.StringIO()) == 0


def test_refresh_images_moves_every_pin_whose_tag_moved_and_keeps_the_rest(tmp_path):
    root = image_root(tmp_path)
    upstream = FakeRegistry({("python", "3.12-slim"): (DIGEST_C, INDEX), ("debian", "trixie-slim"): (DIGEST_B, INDEX),
                             ("moby/buildkit", "buildx-stable-1"): (DIGEST, LIST)})
    out = io.StringIO()
    assert pins.write_images(upstream, {}, True, root, out) == 2
    raw = (root / "ops/Dockerfile.a").read_bytes()
    assert raw == f"FROM python:3.12-slim@sha256:{DIGEST_C} AS a\r\nFROM {PINNED_B}\r\n".encode()
    assert (root / "ops/compose.yml").read_text(encoding="utf-8") == (
        f"services:\n  db:\n    image: python:3.12-slim@sha256:{DIGEST_C}\n")
    printed = out.getvalue().splitlines()
    assert printed == [f"ops/Dockerfile.a:1: {PINNED} -> python:3.12-slim@sha256:{DIGEST_C}",
                       f"ops/compose.yml:3: {PINNED} -> python:3.12-slim@sha256:{DIGEST_C}"]
    assert pins.write_images(upstream, {}, True, root, io.StringIO()) == 0  # idempotent


def test_write_image_moves_one_repository_to_a_new_tag(tmp_path):
    root = image_root(tmp_path)
    upstream = FakeRegistry({("python", "3.13-slim"): (DIGEST_C, INDEX)})
    assert pins.write_images(upstream, {"python": "3.13-slim"}, False, root, io.StringIO()) == 2
    assert f"python:3.13-slim@sha256:{DIGEST_C}" in (root / "ops/compose.yml").read_text(encoding="utf-8")
    assert PINNED_B.encode() in (root / "ops/Dockerfile.a").read_bytes()
    assert upstream.image_calls == [("python", "3.13-slim")]


@pytest.mark.parametrize(("targets", "images", "error"), [
    ({}, {("python", "3.12-slim"): (DIGEST_C, INDEX), ("debian", "trixie-slim"): (DIGEST_C, SINGLE),
          ("moby/buildkit", "buildx-stable-1"): (DIGEST_C, INDEX)}, "not a multi-platform index"),
    ({}, {("python", "3.12-slim"): (DIGEST_C, INDEX), ("moby/buildkit", "buildx-stable-1"): (DIGEST_C, INDEX)},
     KeyError),
    ({"rust": "1.95-trixie"}, {("rust", "1.95-trixie"): (DIGEST_C, INDEX)}, "no pin of rust"),
])
def test_a_write_that_cannot_resolve_every_image_writes_nothing(tmp_path, targets, images, error):
    root = image_root(tmp_path)
    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    out = io.StringIO()
    if isinstance(error, str):
        with pytest.raises(RuntimeError, match=error):
            pins.write_images(FakeRegistry(images), targets, not targets, root, out)
    else:
        with pytest.raises(error):
            pins.write_images(FakeRegistry(images), targets, not targets, root, out)
    assert {path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before
    assert out.getvalue() == ""


def test_main_write_takes_image_and_refresh_images(tmp_path, capsys):
    root = image_root(tmp_path)
    upstream = FakeRegistry({("python", "3.13-slim"): (DIGEST_C, INDEX)})
    assert pins.main(["write", "--image", "python:3.13-slim"], upstream=upstream, root=root) == 0
    assert "2 change(s) written; nothing was committed" in capsys.readouterr().out
    for bad in ("python", f"python:3.13@sha256:{DIGEST}", "python:"):
        with pytest.raises(SystemExit):
            pins.main(["write", "--image", bad], upstream=upstream, root=root)


def test_image_digest_asks_the_registry_by_head_anonymously(monkeypatch):
    requests = []

    class Response:
        def __init__(self, headers, body=b""):
            self.headers, self.body = headers, body

        def read(self):
            return self.body

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

    def urlopen(request, timeout=None):
        headers = dict(request.header_items())
        requests.append((request.get_method(), request.full_url, headers))
        if request.full_url.startswith("https://auth.docker.io/token"):
            return Response({}, b'{"token": "anonymous-token"}')
        if "Authorization" not in headers:
            raise urllib.error.HTTPError(request.full_url, 401, "Unauthorized", {
                "WWW-Authenticate": 'Bearer realm="https://auth.docker.io/token",service="registry.docker.io",'
                                    'scope="repository:library/python:pull"'}, None)
        return Response({"Docker-Content-Digest": f"sha256:{DIGEST}", "Content-Type": INDEX})

    monkeypatch.setenv("GITHUB_TOKEN", "must-not-be-sent")
    monkeypatch.setenv("GH_TOKEN", "must-not-be-sent")
    monkeypatch.setattr(urllib.request, "urlopen", urlopen)  # the token request
    monkeypatch.setattr(pins, "_registry_open", urlopen)  # the manifest HEADs, which follow no redirect
    assert pins.Upstream().image_digest("python", "3.12-slim") == (DIGEST, INDEX)
    assert [(method, url.split("?")[0]) for method, url, _ in requests] == [
        ("HEAD", "https://registry-1.docker.io/v2/library/python/manifests/3.12-slim"),
        ("GET", "https://auth.docker.io/token"),
        ("HEAD", "https://registry-1.docker.io/v2/library/python/manifests/3.12-slim")]
    assert "scope=repository%3Alibrary%2Fpython%3Apull" in requests[1][1]
    assert all("must-not-be-sent" not in str(headers) for _, _, headers in requests)
    assert "Authorization" not in requests[1][2]
    assert requests[2][2]["Authorization"] == "Bearer anonymous-token"


@pytest.mark.parametrize(("name", "url"), [
    ("python", "https://registry-1.docker.io/v2/library/python/manifests/t"),
    ("pgvector/pgvector", "https://registry-1.docker.io/v2/pgvector/pgvector/manifests/t"),
    ("docker.io/library/debian", "https://registry-1.docker.io/v2/library/debian/manifests/t"),
    ("ghcr.io/ggml-org/llama.cpp", "https://ghcr.io/v2/ggml-org/llama.cpp/manifests/t"),
])
def test_image_manifest_urls(name, url):
    assert pins.manifest_url(name, "t") == url


# --- review round 1: a build is trusted only when its Dockerfile was read -------

BUILD_FILES = {
    **IMAGE_COMPOSE,
    "ops/base.df": "FROM ubuntu:latest\n",
    "ops/ok.df": f"FROM {PINNED}\n",
    "ops/Dockerfile": f"FROM {PINNED}\n",
    "ops/compose-build-bad.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile: base.df\n"
                                 "    image: app:local\n",
    "ops/compose-build-ok.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile: ok.df\n"
                                "    image: app:local\n",
    "ops/compose-build-string.yml": "services:\n  app:\n    build: .\n    image: app:local\n",
    "ops/compose-inline.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile_inline: |\n"
                              "        FROM ubuntu:latest\n    image: app:local\n",
    "ops/compose-args.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile.base\n"
                            "      args:\n        BASE: ubuntu:latest\n    image: app:local\n",
    "ops/compose-args-list.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile.base\n"
                                 "      args:\n        - BASE=${BASE_IMAGE}\n    image: app:local\n",
    "ops/compose-remote.yml": "services:\n  app:\n    build: https://github.com/example/repo.git#main\n"
                              "    image: app:local\n",
    "ops/compose-include.yml": "include:\n  - compose-bad.yml\nservices:\n  db:\n" f"    image: {PINNED}\n",
    "ops/compose-extends.yml": "services:\n  db:\n    extends:\n      file: compose.yml\n      service: db\n",
    "ops/compose-build-pull.yml": "services:\n  app:\n    build: .\n    image: python:3.12\n",
}


@pytest.mark.parametrize(("script", "why"), [
    ("docker build -f ops/base.df ops", "builds from ops/base.df:1"),
    ("docker build -t probe -f ops/base.df ops\ndocker run --rm probe true", "builds from ops/base.df:1"),
    ("docker build -f ops/missing.Dockerfile ops", "a Dockerfile the checkout does not have"),
    ("docker build -t probe - <<'EOF'\nFROM ubuntu:latest\nEOF", "standard input"),
    ("docker build -t probe -f - ops <<'EOF'\nFROM ubuntu:latest\nEOF", "standard input"),
    ("docker build https://github.com/example/repo.git#main", "a remote context"),
    ('docker build -f "$OTHER/ops/ok.df" ops', "cannot read"),
    ('docker build -f "$GITHUB_WORKSPACE/ops/base.df" ops', "builds from ops/base.df:1"),
    ('docker build "$GITHUB_WORKSPACE/ops"', None),
    ("docker build", "names no build context"),
    ("docker buildx build -t app:prep -f ops/ok.df ops\ndocker run --rm app:prep true", "its tag can move"),
    ("docker build -t app:prep -o type=local,dest=out -f ops/ok.df ops\ndocker run --rm app:prep true",
     "its tag can move"),
    ("docker build -t app:prep -f ops/ok.df ops\ndocker run --rm --pull always app:prep true", "its tag can move"),
    ("docker build -t app:prep -f ops/ok.df ops\ndocker run --rm --pull=always app:prep true", "its tag can move"),
    ("docker compose -f ops/compose-build-bad.yml up", "builds from ops/base.df:1"),
    ("docker compose -f ops/compose-inline.yml up", "dockerfile_inline"),
    ("docker compose -f ops/compose-args.yml up", "chooses the image ARG BASE"),
    ("docker compose -f ops/compose-args-list.yml up", "chooses the image ARG BASE"),
    ("docker compose -f ops/compose-remote.yml up", "a remote context"),
    ("docker compose -f ops/compose-include.yml up", "`include:` in"),
    ("docker compose -f ops/compose-extends.yml up", "uses `extends:`"),
    ("docker compose -f ops/compose-build-pull.yml pull", "its tag can move"),
    ('docker compose -f "$GITHUB_WORKSPACE/ops/compose-bad.yml" up -d', "its tag can move"),
    ('docker compose -f "$OTHER/compose.yml" up -d', "cannot read"),
])
def test_a_build_is_trusted_only_when_this_guard_read_its_dockerfile(tmp_path, script, why):
    found = reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n", BUILD_FILES))
    if why is None:
        assert found == [], found
    else:
        assert any(why in reason for reason in found), found


@pytest.mark.parametrize("script", [
    "docker buildx build --load -t app:prep -f ops/ok.df ops\ndocker run --rm app:prep true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker run --rm --pull never app:prep true",
    "docker build -t app:prep ops\ndocker run --rm app:prep true",  # ops/Dockerfile, read by default
    "docker compose -f ops/compose-build-ok.yml up --build --wait",
    "docker build -t app:local -f ops/ok.df ops\ndocker compose -f ops/compose-build-string.yml up --wait",
    'docker compose -f ops/compose.yml -f "$RUNNER_TEMP/overlay.yml" up --build -d',  # a step-written overlay: a named gap
    "docker buildx imagetools inspect python:3.12",  # reads metadata, starts nothing
    f"docker buildx imagetools create -t example.com/mirror/python:3.12 {PINNED}",
])
def test_a_build_or_read_this_guard_can_follow_passes(tmp_path, script):
    assert reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n", BUILD_FILES)) == []


@pytest.mark.parametrize(("with_", "why"), [
    ("context: ops\n          file: ops/base.df\n", "builds from ops/base.df:1"),
    ("context: ops\n          file: ops/Dockerfile.base\n          build-args: |\n            BASE=ubuntu:latest\n",
     "chooses the image ARG BASE"),
    ("context: ops\n          file: ops/missing.df\n", "a Dockerfile the checkout does not have"),
    ("context: ${{ inputs.context }}\n", "cannot read"),
    ("file: ops/ok.df\n", "names no context"),
    ("context: ops\n          file: ops/ok.df\n          build-contexts: base=docker-image://ubuntu:latest\n",
     "build-contexts"),
    ("context: ops\n          file: ops/ok.df\n          build-args: |\n            GIT_SHA=${{ github.sha }}\n", None),
    ("context: ops\n", None),  # ops/Dockerfile
    ("context: ops\n          cache-from: type=registry,ref=example.com/cache\n", "`cache-from`"),
])
def test_build_push_action_builds_only_from_a_dockerfile_this_guard_read(tmp_path, with_, why):
    step = f"      - uses: docker/build-push-action@{SHA} # v6\n        with:\n          {with_}"
    found = reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", step)))
    if why is None:
        assert found == [], found
    else:
        assert any(why in reason for reason in found), found


@pytest.mark.parametrize(("text", "why"), [
    ("﻿FROM ubuntu:latest\n", "its tag can move"),
    ("﻿# syntax=docker/dockerfile:1\nFROM scratch\n", "`# syntax=` frontend"),
    (f"FORM {PINNED}\n", "not a Dockerfile instruction"),
    (f"FROM {PINNED}\nRUN <<EOF\nset -e\nEOF\nFROM ubuntu:latest\n", "its tag can move"),
])
def test_a_dockerfile_line_this_guard_cannot_place_is_refused(text, why):
    found = dockerfile_reasons(text)
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("text", [
    f"FROM {PINNED}\nRUN <<EOF\nfrom pathlib import Path\nFROM ubuntu\nEOF\n",
    f"FROM {PINNED}\nRUN <<-'PY' python3\n\tfrom pathlib import Path\n\tPY\nCOPY --from=0 /a /a\n",
    f"FROM {PINNED}\nCOPY <<EOF /notes.txt\nfrom here to there\nEOF\n",
    f"FROM {PINNED}\nRUN <<ONE <<TWO\nfrom a\nONE\nfrom b\nTWO\n",
    f"FROM {PINNED}\nRUN echo --mount=type=bind,from=alpine:3,target=/a\n",
    f"FROM {PINNED}\nhealthcheck CMD true\nSTOPSIGNAL SIGINT\nSHELL [\"/bin/sh\", \"-c\"]\nMAINTAINER x\n",
])
def test_dockerfile_heredocs_and_command_text_are_data(text):
    assert dockerfile_reasons(text) == []


def test_a_composite_action_starts_only_pinned_images(tmp_path):
    action = ("runs:\n  using: composite\n  steps:\n"
              f"    - uses: docker/setup-buildx-action@{SHA} # v3\n")
    root = make_root(tmp_path, "- uses: ./.github/actions/buildx\n", {".github/actions/buildx/action.yml": action})
    assert any("starts the image its own default names" in reason for reason in reasons(root)), reasons(root)


def test_an_action_name_matches_in_any_case(tmp_path):
    step = f"      - uses: Docker/Setup-Buildx-Action@{SHA} # v3\n"
    assert any("starts the image its own default names" in reason
               for reason in reasons(make_root(tmp_path, "", jobs=image_job("", step))))


def test_an_image_name_with_docker_separators_is_a_pin(tmp_path):
    ref = f"example/my__repo-x--y:1.0@sha256:{DIGEST}"
    assert pins.image_refusal(ref) is None
    root = make_root(tmp_path, "", {"ops/Dockerfile.a": f"FROM {ref}\n"})
    assert [(pin.name, pin.tag) for pin in pins.image_pins(root)] == [("example/my__repo-x--y", "1.0")]


def test_write_refuses_an_image_target_that_would_merge_two_tags(tmp_path):
    root = make_root(tmp_path, "", {"ops/Dockerfile.a": f"FROM {PINNED}\n",
                                    "ops/Dockerfile.b": f"FROM python:3.11-slim@sha256:{DIGEST_B}\n"})
    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    with pytest.raises(RuntimeError, match="python:3.11-slim and python:3.12-slim"):
        pins.write_images(FakeRegistry({("python", "3.13-slim"): (DIGEST_C, INDEX)}), {"python": "3.13-slim"},
                          False, root, io.StringIO())
    assert {path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before


def test_a_combined_write_resolves_every_kind_before_it_writes_any(tmp_path):
    root = image_root(tmp_path)  # its workflow pins buildx by sha and BuildKit by digest
    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    upstream = FakeRegistry({("python", "3.12-slim"): (DIGEST_C, INDEX), ("debian", "trixie-slim"): (DIGEST_C, INDEX),
                             ("moby/buildkit", "buildx-stable-1"): (DIGEST_C, SINGLE)},
                            refs={("docker/setup-buildx-action", "v3"): OTHER_SHA})
    with pytest.raises(RuntimeError, match="not a multi-platform index"):
        pins.main(["write", "--refresh-actions", "--refresh-images"], upstream=upstream, root=root)
    assert {path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before


def test_a_combined_write_keeps_both_kinds_of_change_in_one_file(tmp_path, capsys):
    root = image_root(tmp_path)
    upstream = FakeRegistry({("python", "3.12-slim"): (DIGEST, INDEX), ("debian", "trixie-slim"): (DIGEST_B, INDEX),
                             ("moby/buildkit", "buildx-stable-1"): (DIGEST_C, INDEX)},
                            refs={("docker/setup-buildx-action", "v3"): OTHER_SHA})
    assert pins.main(["write", "--refresh-actions", "--refresh-images"], upstream=upstream, root=root) == 0
    text = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    assert f"docker/setup-buildx-action@{OTHER_SHA} # v3" in text
    assert f"moby/buildkit:buildx-stable-1@sha256:{DIGEST_C}" in text
    assert "2 change(s) written" in capsys.readouterr().out


def test_report_names_a_pin_it_cannot_resolve_and_goes_on(tmp_path):
    root = image_root(tmp_path)
    upstream = FakeRegistry({("python", "3.12-slim"): (DIGEST, INDEX),
                             ("moby/buildkit", "buildx-stable-1"): (DIGEST, INDEX)},
                            refs={("docker/setup-buildx-action", "v3"): SHA})  # debian's lookup fails
    out = io.StringIO()
    assert pins.report(upstream, root, out) == 1
    lines = [line for line in out.getvalue().splitlines() if line.startswith("image")]
    assert len(lines) == 4, lines
    assert any("debian:trixie-slim" in line and "UNRESOLVED" in line for line in lines), lines


def test_report_prints_the_new_digest_when_a_tag_now_names_one_platform(tmp_path):
    root = make_root(tmp_path, "", {"ops/Dockerfile.a": f"FROM {PINNED}\n"})
    out = io.StringIO()
    pins.report(FakeRegistry({("python", "3.12-slim"): (DIGEST_C, SINGLE)}), root, out)
    assert f"NOT A MULTI-PLATFORM INDEX ({SINGLE}): sha256:{DIGEST_C}" in out.getvalue()


def test_the_registry_challenge_header_is_read_in_any_case(monkeypatch):
    class Response:
        def __init__(self, headers, body=b""):
            self.headers, self.body = headers, body

        def read(self):
            return self.body

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

    def urlopen(request, timeout=None):
        if request.full_url.startswith("https://auth.example/token"):
            return Response({}, b'{"access_token": "t"}')
        if "Authorization" not in dict(request.header_items()):
            raise urllib.error.HTTPError(request.full_url, 401, "Unauthorized", {
                "Www-Authenticate": 'Bearer realm="https://auth.example/token",service="r",scope="s"'}, None)
        return Response({"docker-content-digest": f"sha256:{DIGEST}", "content-type": INDEX})

    monkeypatch.setattr(urllib.request, "urlopen", urlopen)
    monkeypatch.setattr(pins, "_registry_open", urlopen)
    assert pins.registry_digest("ghcr.io/example/image", "1") == (DIGEST, INDEX)


def test_main_write_help_says_what_each_image_flag_moves(capsys):
    with pytest.raises(SystemExit):
        pins.main(["write", "--help"])
    text = " ".join(capsys.readouterr().out.split())
    assert "the digest its own tag names now" in text and "every pin of that repository" in text


# --- review round 2: heredocs as BuildKit reads them, compose build keys and pulls --

@pytest.mark.parametrize(("text", "why"), [
    (f'FROM {PINNED}\nRUN echo "<<EOF"\nFROM ubuntu:latest\nEOF\n', "its tag can move"),
    (f"FROM {PINNED}\nRUN echo '<<EOF' x\nFROM ubuntu:latest\n", "its tag can move"),
    (f"FROM {PINNED}\nRUN echo a<<EOF\nFROM ubuntu:latest\nEOF\n", "its tag can move"),
    (f"FROM {PINNED}\nRUN cat <<EOF\nno end\n", "has no closing `EOF` line"),
    (f"FROM {PINNED}\nRUN cat <<EOF<x\nFROM ubuntu:latest\n", "cannot read as one"),
    (f"FROM {PINNED}\nRUN cat <<\nFROM ubuntu:latest\n", "cannot read as one"),
    (f"FROM {PINNED}\nRUN cat <<EOF>out\nFROM ubuntu:latest\nEOF\n", "cannot read as one"),
])
def test_a_heredoc_is_only_what_buildkit_reads_as_one(text, why):
    found = dockerfile_reasons(text)
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("text", [
    f"FROM {PINNED}\nRUN 3<<EOF cat <&3\nfrom x\nEOF\n",
    f"FROM {PINNED}\nRUN cat <<EOF > /etc/x\nfrom x\nEOF\n",
    f"FROM {PINNED}\nRUN <<\"EOF\" sh\nfrom x\nEOF\n",
])
def test_a_heredoc_buildkit_reads_is_data(text):
    assert dockerfile_reasons(text) == []


COMPOSE_ROUND2 = {
    **BUILD_FILES,
    "ops/compose-cache.yml": "services:\n  app:\n    build:\n      context: .\n      cache_from:\n"
                             "        - type=registry,ref=example.com/cache\n    image: app:local\n",
    "ops/compose-unknown-key.yml": "services:\n  app:\n    build:\n      context: .\n      frobnicate: 1\n"
                                   "    image: app:local\n",
    "ops/compose-daily.yml": "services:\n  app:\n    image: app:prep\n    pull_policy: daily\n",
    "ops/compose-missing.yml": "services:\n  app:\n    image: app:prep\n    pull_policy: missing\n",
    "ops/sub/compose-second.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile: base.df\n"
                                  "    image: app:local\n",
    "ops/sub/compose-string.yml": "services:\n  app:\n    build: .\n    image: app:local\n",
}


@pytest.mark.parametrize(("script", "why"), [
    ("docker compose -f ops/compose-cache.yml up", "`build.cache_from`"),
    ("docker compose -f ops/compose-unknown-key.yml up", "`build.frobnicate`"),
    ("docker compose -f ops/compose-build-string.yml up --pull always", "its tag can move"),
    ("docker compose -f ops/compose-build-string.yml up --pull=always", "its tag can move"),
    ("docker compose -f ops/compose-build-string.yml run --pull always app true", "its tag can move"),
    ("docker build -t app:prep -f ops/ok.df ops\ndocker compose -f ops/compose-daily.yml up", "its tag can move"),
    ("docker build -t app:prep -f ops/ok.df ops\ndocker compose -f ops/compose-missing.yml up --pull always",
     "its tag can move"),
    # A second file's build context is the first file's directory, not its own.
    ("docker compose -f ops/compose.yml -f ops/sub/compose-second.yml up", "builds from ops/base.df:1"),
    ('docker compose --project-directory "$OTHER" -f ops/compose-build-string.yml up', "cannot read"),
])
def test_compose_builds_and_pulls_are_read_as_compose_reads_them(tmp_path, script, why):
    found = reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n", COMPOSE_ROUND2))
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("script", [
    "docker compose -f ops/compose-build-string.yml up --pull never",
    "docker build -t app:prep -f ops/ok.df ops\ndocker compose -f ops/compose-missing.yml up",
    "docker compose --project-directory ops -f ops/sub/compose-string.yml up --build",  # ops/Dockerfile
])
def test_compose_forms_that_build_from_the_checkout_or_pull_nothing_pass(tmp_path, script):
    assert reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n", COMPOSE_ROUND2)) == []


# --- review round 4 ---------------------------------------------------------------

def run_reasons(tmp_path, script: str, files: dict, extra: str = "") -> list[str]:
    return reasons(make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n{extra}", files))


COMPOSE_ROUND4 = {
    **COMPOSE_ROUND2,
    "ops/compose-policy-build.yml": "services:\n  app:\n    build: .\n    image: python:3.12\n    pull_policy: build\n",
    "ops/compose-policy-never.yml": "services:\n  app:\n    build: .\n    image: python:3.12\n    pull_policy: never\n",
    "ops/compose-no-image.yml": "services:\n  app:\n    build: .\n",
    "ops/compose-mixed.yml": "services:\n  db:\n    image: postgres:18\n  app:\n    build: .\n    image: python:3.12\n",
    "ops/compose-daily-free.yml": "services:\n  app:\n    image: app:prep\n  other:\n    build: .\n    image: python:3.12\n",
    "ops/compose-mixed-ok.yml": f"services:\n  db:\n    image: {PINNED}\n  app:\n    build: .\n    image: python:3.12\n",
}


# Compose's default pull_policy is `missing`: a service with both `build:` and
# `image:` pulls that image first when it is not present, and builds only when
# the pull fails. Only `pull_policy: build` or `never`, `--build`, `--pull
# never` or the `build` subcommand say it is not pulled.
@pytest.mark.parametrize(("script", "why"), [
    ("docker compose -f ops/compose-build-pull.yml up -d", "its tag can move"),
    ("docker compose -f ops/compose-build-pull.yml run --rm app true", "its tag can move"),
    ("docker compose -f ops/compose-build-pull.yml create", "its tag can move"),
    ("docker compose -f ops/compose-build-string.yml up -d", "no earlier step of this job built and loaded `app:local`"),
    ("docker compose -f ops/compose-build-string.yml up --pull missing -d", "no earlier step of this job built"),
    ("docker compose -f ops/compose-mixed.yml pull --ignore-buildable", "`postgres:18`"),
    # `--ignore-buildable` skips only the buildable service: the other is pulled, even under a tag a step built.
    ("docker build -t app:prep -f ops/ok.df ops\ndocker compose -f ops/compose-daily-free.yml pull --ignore-buildable",
     "fetches it from a registry even though an earlier step built it"),
    ("docker compose -f ops/compose-mixed.yml pull", "`python:3.12`"),
])
def test_a_buildable_compose_service_is_judged_unless_it_is_shown_not_to_pull(tmp_path, script, why):
    found = run_reasons(tmp_path, script, COMPOSE_ROUND4)
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("script", [
    "docker compose -f ops/compose-build-pull.yml up --build -d",
    "docker compose -f ops/compose-build-pull.yml up --pull never -d",
    "docker compose -f ops/compose-build-pull.yml build",
    "docker compose -f ops/compose-mixed.yml build",  # builds app; starts and pulls nothing
    "docker compose -f ops/compose-policy-build.yml up -d",
    "docker compose -f ops/compose-policy-never.yml up -d",
    "docker compose -f ops/compose-no-image.yml up -d",  # compose names and builds the image itself
    "docker compose -f ops/compose-mixed-ok.yml pull --ignore-buildable",
    "docker build -t app:local -f ops/ok.df ops\ndocker compose -f ops/compose-build-string.yml up -d",
])
def test_a_buildable_compose_service_that_is_built_not_pulled_passes(tmp_path, script):
    assert run_reasons(tmp_path, script, COMPOSE_ROUND4) == []


CD_FILES = {
    **BUILD_FILES,
    "x.df": f"FROM {PINNED}\n",
    "sub/x.df": "FROM ubuntu:latest\n",
    "sub/compose.yml": "services:\n  db:\n    image: postgres:18\n",
    "compose.yml": f"services:\n  db:\n    image: {PINNED}\n",
}


# A docker or compose path after a directory change, or under a working
# directory this guard cannot read, is refused with that cause.
@pytest.mark.parametrize(("script", "extra", "why"), [
    ("cd sub\ndocker build -t example/app:1 -f x.df .\ndocker run --rm example/app:1 true", "",
     "follows a directory change"),
    ("cd sub\ndocker build -t example/app:1 .", "", "follows a directory change"),
    ("cd ops\ndocker build -f Dockerfile.base .", "", "follows a directory change"),
    ("pushd sub\ndocker compose -f compose.yml up -d", "", "follows a directory change"),
    ('cd ops\ndocker compose --project-directory . -f "$GITHUB_WORKSPACE/ops/compose.yml" up --build -d', "",
     "follows a directory change"),
    ("docker build -f ops/ok.df .", "  working-directory: ${{ matrix.dir }}\n", "is an expression"),
    ("docker compose -f compose.yml up -d", "  working-directory: ${{ matrix.dir }}\n", "is an expression"),
])
def test_a_docker_path_after_a_directory_change_is_refused_with_its_cause(tmp_path, script, extra, why):
    found = run_reasons(tmp_path, script, CD_FILES, extra)
    assert any(why in reason for reason in found), found
    assert not any("the checkout does not have" in reason for reason in found), found


@pytest.mark.parametrize(("script", "extra"), [
    ("docker build -t app:prep -f ops/ok.df ops\ncd ops\ndocker run --rm app:prep true", ""),
    ('cd ops\ndocker build -t app:prep -f "$GITHUB_WORKSPACE/ops/ok.df" .\ndocker run --rm app:prep true', ""),
    ('cd ops\ndocker compose -f "$GITHUB_WORKSPACE/compose.yml" up -d', ""),
    ("docker build -t app:prep -f ok.df .\ndocker run --rm app:prep true", "  working-directory: ops\n"),
])
def test_a_docker_path_this_guard_can_place_passes(tmp_path, script, extra):
    assert run_reasons(tmp_path, script, CD_FILES, extra) == []


# Every file the guard opens is read before its shape or encoding is used: a
# bad one is a finding that names it, never a crash.
@pytest.mark.parametrize(("files", "script", "why"), [
    ({"ops/c.yml": "services:\n  - db\n"}, "docker compose -f ops/c.yml up -d", "`services:` in ops/c.yml"),
    ({"ops/c.yml": "services:\n  db:\n    image: x\n    pull_policy: [always]\n"},
     "docker compose -f ops/c.yml up -d", "`pull_policy`"),
    ({"ops/c.yml": "services:\n  app:\n    build:\n      context: .\n      frob: 1\n      1: x\n    image: x:1\n"},
     "docker compose -f ops/c.yml up --build -d", "`build.1`"),
    ({"ops/c.yml": b"services:\n  db:\n    image: caf\xe9\n"}, "docker compose -f ops/c.yml up -d", "not UTF-8"),
    ({"ops/x.df": b"# caf\xe9\nFROM python:3.12\n"}, "docker build -f ops/x.df ops", "not UTF-8"),
    ({"ops/req.txt": b"# caf\xe9\n"}, "pip install --require-hashes -r ops/req.txt", "not UTF-8"),
])
def test_a_file_the_guard_cannot_read_is_a_finding_not_a_crash(tmp_path, files, script, why):
    root = make_root(tmp_path, f"- run: |\n{textwrap.indent(script, '    ')}\n")
    for path, content in files.items():
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        (root / path).write_bytes(content if isinstance(content, bytes) else content.encode())
    found = [finding.reason for finding in pins.check(root)]
    assert any(why in reason for reason in found), found


def test_a_tracked_dockerfile_workflow_or_action_that_is_not_utf8_is_a_finding(tmp_path):
    root = make_root(tmp_path, "- uses: ./.github/actions/a\n", {".github/actions/a/action.yml": "runs:\n  using: composite\n  steps: []\n"})
    (root / "ops").mkdir()
    (root / "ops/Dockerfile.latin").write_bytes(b"# caf\xe9\nFROM scratch\n")
    (root / ".github/workflows/latin.yml").write_bytes(b"on: push\n# caf\xe9\njobs: {}\n")
    (root / ".github/actions/a/action.yml").write_bytes(b"# caf\xe9\nruns:\n  using: composite\n  steps: []\n")
    found = [(finding.file, finding.reason) for finding in pins.check(root)]
    for file in ("ops/Dockerfile.latin", ".github/workflows/latin.yml", ".github/actions/a/action.yml"):
        assert any(where == file and "not UTF-8" in reason for where, reason in found), found


def test_a_workflow_that_is_not_yaml_is_a_finding(tmp_path):
    root = make_root(tmp_path, "- run: echo hi\n")
    (root / ".github/workflows/broken.yml").write_text("on: push\njobs: [\n", encoding="utf-8")
    found = [(finding.file, finding.reason) for finding in pins.check(root)]
    assert any(file == ".github/workflows/broken.yml" and "not YAML" in reason for file, reason in found), found


# A local tag that nothing built is refused for that cause.
@pytest.mark.parametrize(("script", "why"), [
    ("docker run --rm app:prep true", "no earlier step of this job built and loaded `app:prep`"),
    ("docker build -t app:prep -f ops/ok.df ops\ndocker run --rm --pull always app:prep true",
     "fetches it from a registry even though an earlier step built it"),
])
def test_an_image_nothing_built_is_refused_with_the_true_cause(tmp_path, script, why):
    found = run_reasons(tmp_path, script, BUILD_FILES)
    assert any(why in reason for reason in found), found


# A plain `docker build` runs on the engine's default builder, which loads
# what it builds, whatever builder `docker buildx use` or setup-buildx-action
# selected (https://docs.docker.com/build/builders/); BUILDX_BUILDER and the
# action's `install: true` send it to another builder, which does not.
def test_a_plain_docker_build_after_setup_buildx_is_still_loaded(tmp_path):
    steps = (f"      - uses: {BUILDX}\n        with:\n          driver-opts: image=moby/buildkit:v0.35.2@sha256:{DIGEST}\n"
             "      - run: |\n          docker build -t app:prep -f ops/ok.df ops\n          docker run --rm app:prep true\n")
    assert reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", steps))) == []


@pytest.mark.parametrize(("steps", "why"), [
    ("      - run: |\n          docker build -t app:prep -f ops/ok.df ops\n          docker run --rm app:prep true\n"
     "        env:\n          BUILDX_BUILDER: builder\n", "BUILDX_BUILDER"),
    ('      - run: echo "BUILDX_BUILDER=builder" >> "$GITHUB_ENV"\n'
     "      - run: |\n          docker build -t app:prep -f ops/ok.df ops\n          docker run --rm app:prep true\n",
     "BUILDX_BUILDER"),
    (f"      - uses: {BUILDX}\n        with:\n          install: true\n"
     f"          driver-opts: image=moby/buildkit:v0.35.2@sha256:{DIGEST}\n", "`install: true`"),
    ("      - run: docker build --builder b -t app:prep -f ops/ok.df ops\n", "an option this guard does not read"),
    ("      - run: docker buildx install\n", "not a subcommand this guard reads"),
])
def test_a_plain_build_sent_to_another_builder_is_refused(tmp_path, steps, why):
    found = reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", steps)))
    assert any(why in reason for reason in found), found


def test_a_plain_build_with_load_may_run_under_buildx_builder(tmp_path):
    steps = ("      - run: |\n          docker build --load -t app:prep -f ops/ok.df ops\n          docker run --rm app:prep true\n"
             "        env:\n          BUILDX_BUILDER: builder\n")
    assert reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", steps))) == []


# BuildKit splits a Dockerfile only at a newline: a form feed, file separator
# or Unicode line separator is part of its line.
@pytest.mark.parametrize("text", [
    f"FROM {PINNED}\nRUN echo a\x0cFROM ubuntu:latest\n",
    f"FROM {PINNED}\nRUN echo a FROM ubuntu:latest\n",
    f"FROM {PINNED}\nRUN echo a\x1cFROM ubuntu:latest\n",
    f"FROM {PINNED}\r\nRUN echo a\r\n",
])
def test_a_dockerfile_is_split_into_lines_only_at_a_newline(text):
    assert dockerfile_reasons(text) == []


def test_build_args_and_driver_opts_are_split_only_at_a_newline(tmp_path):
    step = (f"      - uses: docker/build-push-action@{SHA} # v6\n        with:\n          context: ops\n"
            "          file: ops/Dockerfile.base\n          build-args: \"GIT=1\\fBASE=ubuntu:latest\"\n")
    found = reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", step)))
    assert not any("ARG BASE" in reason for reason in found), found


# BUILDKIT_SYNTAX chooses the frontend image, as `# syntax=` does, and an SBOM
# runs a scanner image a tag chooses.
@pytest.mark.parametrize(("script", "why"), [
    ("docker build --build-arg BUILDKIT_SYNTAX=docker/dockerfile:1 -f ops/ok.df ops", "BUILDKIT_SYNTAX"),
    ("docker build --build-arg BUILDKIT_SYNTAX -f ops/ok.df ops", "BUILDKIT_SYNTAX"),
    ("docker compose -f ops/c-syntax.yml up --build -d", "BUILDKIT_SYNTAX"),
    ("docker compose -f ops/c-syntax-list.yml up --build -d", "BUILDKIT_SYNTAX"),
    ("docker build --sbom=true -f ops/ok.df ops", "SBOM"),
    ("docker buildx build --sbom=generator=example/scanner:1 -f ops/ok.df ops", "SBOM"),
])
def test_a_build_that_chooses_its_frontend_or_scanner_image_is_refused(tmp_path, script, why):
    files = {**BUILD_FILES,
             "ops/c-syntax.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile: ok.df\n"
                                 "      args:\n        BUILDKIT_SYNTAX: docker/dockerfile:1\n",
             "ops/c-syntax-list.yml": "services:\n  app:\n    build:\n      context: .\n      dockerfile: ok.df\n"
                                      "      args:\n        - BUILDKIT_SYNTAX=docker/dockerfile:1\n"}
    found = run_reasons(tmp_path, script, files)
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize(("with_", "why"), [
    ("context: ops\n          file: ops/ok.df\n          build-args: |\n            BUILDKIT_SYNTAX=docker/dockerfile:1\n",
     "BUILDKIT_SYNTAX"),
    ("context: ops\n          file: ops/ok.df\n          sbom: true\n", "SBOM"),
    ("context: ops\n          file: ops/ok.df\n          attests: type=sbom\n", "SBOM"),
    (f"context: ops\n          file: ops/ok.df\n          build-args: |\n            BUILDKIT_SYNTAX=docker/dockerfile:1@sha256:{DIGEST}\n",
     None),
    ("context: ops\n          file: ops/ok.df\n          sbom: false\n          provenance: mode=max\n", None),
    ("context: ops\n          file: ops/ok.df\n          attests: type=provenance,mode=max\n", None),
])
def test_build_push_action_may_not_choose_its_frontend_or_scanner_image(tmp_path, with_, why):
    step = f"      - uses: docker/build-push-action@{SHA} # v6\n        with:\n          {with_}"
    found = reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", step)))
    if why is None:
        assert found == [], found
    else:
        assert any(why in reason for reason in found), found


def test_a_pinned_frontend_build_argument_passes(tmp_path):
    script = f"docker build --build-arg BUILDKIT_SYNTAX=docker/dockerfile:1@sha256:{DIGEST} -f ops/ok.df ops"
    assert run_reasons(tmp_path, script, BUILD_FILES) == []


# A `docker://` or `docker-image://` reference is an image pin `report` and
# `write` see.
def test_image_pins_include_a_reference_behind_a_docker_transport(tmp_path):
    root = make_root(tmp_path, "", {"ops/a.txt": f"docker://{PINNED}\ndocker-image://{PINNED_B}\n"})
    assert [(pin.name, pin.tag) for pin in pins.image_pins(root)] == [("python", "3.12-slim"),
                                                                      ("debian", "trixie-slim")]


# report goes on past any lookup it cannot make, so one failure hides no pin.
def test_report_goes_on_past_an_action_or_package_it_cannot_resolve(tmp_path):
    root = image_root(tmp_path)
    (root / "rust/ci").mkdir(parents=True, exist_ok=True)
    (root / "rust/ci/requirements-x.txt").write_text(f"pyyaml==6.0.4 --hash=sha256:{DIGEST}\n", encoding="utf-8")
    upstream = FakeRegistry({("python", "3.12-slim"): (DIGEST, INDEX), ("debian", "trixie-slim"): (DIGEST_B, INDEX),
                             ("moby/buildkit", "buildx-stable-1"): (DIGEST, INDEX)})  # no action ref, no package
    out = io.StringIO()
    assert pins.report(upstream, root, out) == 1
    text = out.getvalue()
    assert "docker/setup-buildx-action" in text and "UNRESOLVED" in text, text
    assert len([line for line in text.splitlines() if line.startswith("image")]) == 4, text


@pytest.mark.parametrize("argv", [
    ["write", "--image", "python:3.13-slim", "--image", "python:3.14-slim"],
    ["write", "--action", "docker/setup-buildx-action@v3", "--action", "docker/setup-buildx-action@v4"],
    ["write", "--requirement", "pyyaml==6.0.4", "--requirement", "PyYAML==6.0.5"],
])
def test_write_refuses_one_target_named_twice(tmp_path, argv, capsys):
    with pytest.raises(SystemExit):
        pins.main(argv, upstream=FakeRegistry(), root=image_root(tmp_path))
    assert "twice" in capsys.readouterr().err


# --- review round 4: the Codex second review ---------------------------------------

# Only compose's own options count as evidence: `run` passes everything after
# the service to the container, and a command's `--pull` overrides the file's
# pull_policy.
@pytest.mark.parametrize(("script", "why"), [
    ("docker compose -f ops/compose-build-pull.yml run --rm app ./verify --build", "its tag can move"),
    ("docker compose -f ops/compose-build-pull.yml run --rm app ./verify --pull never", "its tag can move"),
    ("docker compose -f ops/compose-policy-never.yml up --pull missing -d", "its tag can move"),
    ("docker compose -f ops/compose-policy-never.yml up --pull always -d", "its tag can move"),
])
def test_only_compose_options_show_a_service_is_built(tmp_path, script, why):
    found = run_reasons(tmp_path, script, COMPOSE_ROUND4)
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("script", [
    "docker compose -f ops/compose-build-pull.yml run --build --rm app ./verify",
    "docker compose -f ops/compose-build-pull.yml run --rm --build app true",
    "docker compose -f ops/compose-build-pull.yml up -d --build app",
    "docker compose -f ops/compose-build-pull.yml up --pull never -d",
    "docker compose -f ops/compose-build-dict.yml up -d",  # build: {} is the default context
    "docker compose -f ops/compose-build-always.yml build",  # builds the tag; pulls nothing
])
def test_compose_forms_that_build_their_image_pass(tmp_path, script):
    files = {**COMPOSE_ROUND4,
             "ops/compose-build-dict.yml": "services:\n  app:\n    build: {}\n",
             "ops/compose-build-always.yml": "services:\n  app:\n    build: .\n    image: python:3.12\n"
                                             "    pull_policy: always\n"}
    assert run_reasons(tmp_path, script, files) == []


# A wrapper that changes directory moves every relative path after it.
@pytest.mark.parametrize("script", [
    "env -C sub docker build -t example/app:1 -f x.df .\ndocker run --rm example/app:1 true",
    "env --chdir=sub docker build -f x.df .",
    "sudo -D sub docker build -f x.df .",
    "sudo --chdir sub docker compose -f compose.yml up -d",
    "env -C sub pip install --require-hashes -r req.txt",
])
def test_a_wrapper_that_changes_directory_moves_the_paths_after_it(tmp_path, script):
    found = run_reasons(tmp_path, script, CD_FILES)
    assert any("follows a directory change" in reason for reason in found), found


def test_a_wrapper_that_keeps_the_directory_keeps_its_paths(tmp_path):
    script = "env FOO=1 docker build -t app:prep -f ops/ok.df ops\nsudo -E docker run --rm app:prep true"
    assert run_reasons(tmp_path, script, CD_FILES) == []


# A line continuation joins the lines with nothing between them, as BuildKit
# joins them.
@pytest.mark.parametrize(("text", "why"), [
    (f"FROM {PINNED}\nRUN --mount=type=bind,\\\nfrom=alpine:3.21,target=/src ls /src\n", "`RUN --mount` source"),
    (f"FROM {PINNED}\nCOPY --from=\\\nalpine:3.21 /a /b\n", "`COPY --from=`"),
])
def test_a_continuation_joins_its_lines_as_buildkit_does(text, why):
    found = dockerfile_reasons(text)
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("text", [
    f"FROM {PINNED}\nRUN apt-get update && \\\n    apt-get install -y curl\n",
    f"FROM {PINNED}\nCOPY <<EOF /x\nEOF  \nFROM ubuntu:latest\nEOF\n",  # the closing line is exact
])
def test_a_continuation_or_heredoc_buildkit_reads_passes(text):
    assert dockerfile_reasons(text) == []


# A built tag's credit ends when a step removes or re-points the tag.
@pytest.mark.parametrize("script", [
    "docker build -t app:prep -f ops/ok.df ops\ndocker image rm app:prep\ndocker run --rm app:prep true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker image rm -f other:1 app:prep\ndocker run --rm app:prep true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker image prune -a -f\ndocker run --rm app:prep true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker tag python:3.12 app:prep\ndocker run --rm app:prep true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker image rm \"$OLD\"\ndocker run --rm app:prep true",
])
def test_a_removed_or_retagged_build_is_no_longer_credited(tmp_path, script):
    found = run_reasons(tmp_path, script, BUILD_FILES)
    assert any("no earlier step of this job built and loaded `app:prep`" in reason for reason in found), found


@pytest.mark.parametrize("script", [
    "docker build -t app:prep -f ops/ok.df ops\ndocker image rm other:1\ndocker run --rm app:prep true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker image prune -f\ndocker run --rm app:prep true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker tag app:prep app:copy\ndocker run --rm app:copy true",
])
def test_removing_or_tagging_another_image_keeps_the_credit(tmp_path, script):
    assert run_reasons(tmp_path, script, BUILD_FILES) == []


def test_a_removal_in_one_step_ends_the_credit_for_the_job(tmp_path):
    jobs = ("jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n"
            "      - run: docker build -t app:prep -f ops/ok.df ops\n"
            "      - run: docker image rm app:prep\n"
            "      - run: docker run --rm app:prep true\n")
    assert any("no earlier step" in reason for reason in reasons(make_root(tmp_path, "", BUILD_FILES, jobs=jobs)))


def test_a_composite_action_credits_a_build_to_its_later_steps(tmp_path):
    action = ("runs:\n  using: composite\n  steps:\n"
              "    - run: docker build -t app:prep -f ops/ok.df ops\n      shell: bash\n"
              "    - run: docker run --rm app:prep true\n      shell: bash\n")
    root = make_root(tmp_path, "- uses: ./.github/actions/build\n",
                     {**BUILD_FILES, ".github/actions/build/action.yml": action})
    assert reasons(root) == []


def test_a_compose_build_argument_that_is_not_a_string_is_a_finding(tmp_path):
    files = {**BUILD_FILES, "ops/c-args.yml": "services:\n  app:\n    build:\n      context: .\n"
                                               "      dockerfile: ok.df\n      args:\n        - LABEL: owner=ci\n"}
    found = run_reasons(tmp_path, "docker compose -f ops/c-args.yml up --build -d", files)
    assert any("build argument" in reason for reason in found), found


# The registry is asked by HEAD only: a redirect is not followed, because
# following it can turn the HEAD into a GET, which counts as a pull.
def test_a_registry_redirect_is_refused_not_followed(monkeypatch):
    def registry_open(request, timeout=None):
        raise urllib.error.HTTPError(request.full_url, 302, "Found", {"Location": "https://elsewhere.example/m"},
                                     None)

    monkeypatch.setattr(pins, "_registry_open", registry_open)
    with pytest.raises(RuntimeError, match="redirect"):
        pins.registry_digest("python", "3.12-slim")
    request = urllib.request.Request("https://registry.example/v2/x/manifests/1", method="HEAD")
    assert pins._NoRedirect().redirect_request(request, None, 302, "Found", {}, "https://elsewhere.example/") is None


# A write that fails while it replaces files puts back every file it changed.
def test_a_write_that_fails_part_way_restores_every_file(tmp_path, monkeypatch):
    first, second = tmp_path / "a.txt", tmp_path / "b.txt"
    first.write_bytes(b"old a\n")
    second.write_bytes(b"old b\n")
    staging = pins.Staging()
    staging.stage(first, "new a\n")
    staging.stage(second, "new b\n")
    staging.messages.append("a change")
    real_replace = pins.os.replace

    def replace(source, target):
        if Path(target).name == "b.txt":
            raise PermissionError("locked")
        return real_replace(source, target)

    monkeypatch.setattr(pins.os, "replace", replace)
    out = io.StringIO()
    with pytest.raises(PermissionError):
        staging.commit(out)
    assert first.read_bytes() == b"old a\n" and second.read_bytes() == b"old b\n"
    assert not list(tmp_path.glob("*.tmp")), list(tmp_path.iterdir())
    assert "a change" not in out.getvalue()


# Docker Hub answers to several spellings of one repository: `write --image`
# moves them together, as the tree scan reads them as one.
def test_write_image_moves_every_docker_hub_spelling_of_a_repository(tmp_path):
    root = make_root(tmp_path, "", {"ops/Dockerfile.a": f"FROM debian:trixie-slim@sha256:{DIGEST}\n",
                                    "ops/Dockerfile.b": f"FROM docker.io/library/debian:trixie-slim@sha256:{DIGEST}\n"})
    upstream = FakeRegistry({("debian", "trixie"): (DIGEST_C, INDEX),
                             ("docker.io/library/debian", "trixie"): (DIGEST_C, INDEX)})
    assert pins.write_images(upstream, {"debian": "trixie"}, False, root, out=io.StringIO()) == 2
    assert (root / "ops/Dockerfile.b").read_text() == f"FROM docker.io/library/debian:trixie@sha256:{DIGEST_C}\n"


def test_write_refuses_one_repository_named_twice_under_two_spellings(tmp_path, capsys):
    with pytest.raises(SystemExit):
        pins.main(["write", "--image", "debian:a", "--image", "docker.io/library/debian:b"],
                  upstream=FakeRegistry(), root=image_root(tmp_path))
    assert "twice" in capsys.readouterr().err


# --- review round 5 ---------------------------------------------------------------
#
# One rule: where this guard cannot read a word that decides whether an image is
# pulled or which file is read (a variable, "$@", a function's body, a loop), it
# refuses, or takes the pulling or the moved case.

BUILT_APP = "docker build -t app:local -f ops/ok.df ops\n"
HELPER = 'compose() {\n  docker compose -f ops/compose-build-string.yml "$@"\n}\n'
UNREAD = "is a word this guard cannot read"

ROUND5 = {
    **COMPOSE_ROUND4,
    "ops/compose-image-number.yml": "services:\n  app:\n    build: .\n    image: 3\n",
    "ops/compose-image-bool.yml": "services:\n  app:\n    build: .\n    image: yes\n",
    "ops/compose-scalar.yml": "just text\n",
    "ops/compose-list.yml": "- a\n- b\n",
    "ops/compose-reset.yml": f"services:\n  app:\n    build: !reset null\n    image: {PINNED}\n"
                             "    ports: !reset []\n    environment: !override\n      A: '1'\n",
    "ops/compose-reset-image.yml": "services:\n  app:\n    image: !reset null\n",
    "ops/compose-deep.yml": "services: " + "[" * 3000 + "]" * 3000 + "\n",
}


# A function's "$@" is read from each call; a word this guard cannot read where
# compose reads its subcommand or options makes every service count as pulled.
@pytest.mark.parametrize(("script", "why"), [
    (BUILT_APP + HELPER + "compose up --pull always -d", "fetches it from a registry even though an earlier step"),
    (BUILT_APP + HELPER + "compose pull", "fetches it from a registry even though an earlier step"),
    (BUILT_APP + HELPER + "compose run --pull always --rm app true", "fetches it from a registry even though"),
    ('m() {\n  docker compose -f ops/compose-mixed.yml "$@"\n}\nm up -d', "`postgres:18`"),
    # A function that calls a function that calls compose.
    ('inner() {\n  docker compose -f ops/compose-mixed.yml "$@"\n}\nouter() {\n  inner "$@"\n}\nouter up -d',
     "`postgres:18`"),
    ('m() { docker compose -f ops/compose-mixed.yml "$1" -d; }\nm up', "`postgres:18`"),
    (BUILT_APP + "SUB=pull\ndocker compose -f ops/compose-build-string.yml $SUB", UNREAD),
    (BUILT_APP + "FLAGS='--pull always'\ndocker compose -f ops/compose-build-string.yml up $FLAGS -d", UNREAD),
    (BUILT_APP + 'docker compose -f ops/compose-build-string.yml run "$SERVICE" true', UNREAD),
    (BUILT_APP + 'docker compose -f ops/compose-build-string.yml "$@"', UNREAD),
    # A helper whose positional words this guard cannot follow keeps them unread.
    (BUILT_APP + 'c() {\n  shift\n  docker compose -f ops/compose-build-string.yml "$@"\n}\nc x up -d', UNREAD),
    ("docker compose -f ops/compose-mixed.yml frob", "is not a subcommand this guard reads"),
])
def test_a_word_that_decides_what_compose_pulls_is_read_or_taken_as_pulling(tmp_path, script, why):
    found = run_reasons(tmp_path, script, ROUND5)
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("script", [
    BUILT_APP + HELPER + "compose up --no-build --wait\ncompose logs\ncompose down --volumes",
    BUILT_APP + HELPER + "compose run --rm --no-deps app true",
    # Words after `run`'s service are the container's own.
    BUILT_APP + 'docker compose -f ops/compose-build-string.yml run --rm app "$@"',
    BUILT_APP + 'docker compose -f ops/compose-build-string.yml logs "$SERVICE"',
    "docker compose -f ops/compose-mixed.yml start",
    "docker compose -f ops/compose-mixed.yml restart db",
    # `run`'s own options take values before the service.
    BUILT_APP + "docker compose -f ops/compose-build-string.yml run --pull never --rm app true",
    "docker compose -f ops/compose-build-pull.yml run -e X=1 --build app true",
    "docker compose -f ops/compose-build-pull.yml run --name probe -w /src --build app true",
])
def test_compose_forms_this_guard_reads_whole_pass(tmp_path, script):
    assert run_reasons(tmp_path, script, ROUND5) == []


# A directory change is followed in the order the shell runs it: a loop's next
# pass, a function called after a cd, and an exit handler.
@pytest.mark.parametrize(("script", "shell"), [
    ("for d in a b; do\n  docker build -t example/app:1 -f x.df .\n  cd sub\ndone", "bash"),
    ("while true; do\n  docker build -f x.df .\n  cd sub\ndone", "bash"),
    ("b() {\n  docker build -t example/app:1 -f x.df .\n}\ncd sub\nb", "bash"),
    ("cleanup() {\n  docker build -f x.df .\n}\ntrap cleanup EXIT\ncd sub", "bash"),
    ("go() {\n  cd sub\n}\nfor d in a b; do\n  docker build -f x.df .\n  go\ndone", "bash"),
    ("function B { docker build -f x.df . }\ncd sub\nB", "pwsh"),
    ("foreach ($d in 'a', 'b') { docker build -f x.df .; cd sub }", "pwsh"),
    ("Get-ChildItem | ForEach-Object { docker build -f x.df .; Set-Location sub }", "pwsh"),
])
def test_a_directory_change_is_followed_in_the_order_the_shell_runs_it(tmp_path, script, shell):
    found = run_reasons(tmp_path, script, CD_FILES, f"  shell: {shell}\n")
    assert any("follows a directory change" in reason for reason in found), found


@pytest.mark.parametrize(("script", "shell"), [
    ("for d in a b; do\n  docker build -f x.df .\ndone\ncd sub", "bash"),
    ("b() {\n  docker build -t example/app:1 -f x.df .\n}\nb\ncd sub", "bash"),
    ("function B { docker build -f x.df . }\nB", "pwsh"),
])
def test_a_directory_change_after_the_build_keeps_its_paths(tmp_path, script, shell):
    assert run_reasons(tmp_path, script, CD_FILES, f"  shell: {shell}\n") == []


# A build inside a function counts where the function runs, not where it is
# defined.
@pytest.mark.parametrize(("script", "why"), [
    ("b() {\n  docker build -t app:prep -f ops/ok.df ops\n}\ndocker run --rm app:prep true",
     "no earlier step of this job built and loaded `app:prep`"),
    ("docker run --rm app:prep true\nb() {\n  docker build -t app:prep -f ops/ok.df ops\n}\nb",
     "no earlier step of this job built and loaded `app:prep`"),
])
def test_a_build_in_a_function_counts_only_where_it_is_called(tmp_path, script, why):
    found = run_reasons(tmp_path, script, BUILD_FILES)
    assert any(why in reason for reason in found), found


# A function is matched by the word that names it (PowerShell's without case
# or a scope), and one no call this guard reads reaches is judged where it is
# defined, crediting none of its builds.
@pytest.mark.parametrize(("script", "shell", "why"), [
    ('unused() {\n  docker compose -f ops/compose-mixed.yml "$@"\n}\n', "bash", "`postgres:18`"),
    ("Echo() {\n  docker compose -f ops/compose-mixed.yml pull\n}\nEcho", "bash", "`postgres:18`"),
    ("function global:B { docker compose -f ops/compose-mixed.yml pull }\nB", "pwsh", "`postgres:18`"),
    ("function B { docker compose -f ops/compose-mixed.yml pull }\nb", "pwsh", "`postgres:18`"),
])
def test_a_function_is_judged_however_it_is_named_or_reached(tmp_path, script, shell, why):
    found = run_reasons(tmp_path, script, COMPOSE_ROUND4, f"  shell: {shell}\n")
    assert any(why in reason for reason in found), found


def test_a_bash_function_does_not_stand_for_a_command_spelt_in_another_case(tmp_path):
    # Bash matches a function by its exact name: `helper` here runs a program,
    # not the `Helper` function, so it is judged as the command it is.
    found = run_reasons(tmp_path, "Helper() { :; }\nHelper\nhelper", BUILD_FILES)
    assert any("`helper` is not a command this guard recognises" in reason for reason in found), found


def test_an_uncalled_function_credits_no_build(tmp_path):
    script = "b() {\n  docker build -t app:prep -f ops/ok.df ops\n}\n"
    jobs = ("jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n"
            f"      - run: |\n{textwrap.indent(script, '          ')}"
            "      - run: docker run --rm app:prep true\n")
    found = reasons(make_root(tmp_path, "", BUILD_FILES, jobs=jobs))
    assert any("no earlier step of this job built and loaded `app:prep`" in reason for reason in found), found


def test_a_build_in_a_called_function_is_credited(tmp_path):
    script = "b() {\n  docker build -t app:prep -f ops/ok.df ops\n}\nb\ndocker run --rm app:prep true"
    assert run_reasons(tmp_path, script, BUILD_FILES) == []


# A function named after a command this guard reads hides which of the two a
# line runs, so it is refused, under the name its shell matches: PowerShell's
# without case or a scope, and any spelling of pip or Python the guard reads.
SHADOWED = "which hides the command this guard reads under that name"


@pytest.mark.parametrize(("script", "shell"), [
    ("docker run --rm postgres:18 true\ndocker() { :; }", "bash"),
    ("pip install requests\npip() { :; }", "bash"),
    ("cd() { :; }\ncd ops\ndocker build -t app:prep -f ok.df .", "bash"),
    ("b() { docker run --rm postgres:18 true; }\nb\ndocker() { :; }", "bash"),
    ("pip3.11 install requests\npip3.11() { :; }", "bash"),
    ("python3.12 -m pip install requests\npython3.12() { :; }", "bash"),
    ("docker run --rm postgres:18 true\nfunction Docker { }", "pwsh"),
    ("docker run --rm postgres:18 true\nfunction global:docker { }", "pwsh"),
])
def test_a_function_named_after_a_command_the_guard_reads_is_refused(tmp_path, script, shell):
    found = run_reasons(tmp_path, script, BUILD_FILES, f"  shell: {shell}\n")
    assert any(SHADOWED in reason for reason in found), found


def test_a_helper_with_a_name_of_its_own_is_read_through(tmp_path):
    script = "build_app() { docker build -t app:prep -f ops/ok.df ops; }\nbuild_app\ndocker run --rm app:prep true"
    assert run_reasons(tmp_path, script, BUILD_FILES) == []


# Build credit follows the name Docker stores, under every spelling of it.
@pytest.mark.parametrize("script", [
    "docker build -t app -f ops/ok.df ops\ndocker image rm app:latest\ndocker run --rm app true",
    "docker build -t app:local -f ops/ok.df ops\ndocker image rm docker.io/library/app:local\n"
    "docker run --rm app:local true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker image prune --all=true -f\ndocker run --rm app:prep true",
    "docker build -t app:local -f ops/ok.df ops\ndocker compose -f ops/compose-build-string.yml down --rmi all\n"
    "docker run --rm app:local true",
    # Docker folds only docker.io and index.docker.io: a mirror's name is another image.
    "docker build -t mirror.gcr.io/library/app:1 -f ops/ok.df ops\ndocker run --rm app:1 true",
    "docker build -t registry-1.docker.io/library/app:1 -f ops/ok.df ops\ndocker run --rm app:1 true",
    "docker build -t app:local -f ops/ok.df ops\ndocker compose -f ops/compose-build-string.yml down --rmi=local\n"
    "docker run --rm app:local true",
    'docker build -t app:local -f ops/ok.df ops\ndocker compose -f ops/compose-build-string.yml down $FLAGS\n'
    "docker run --rm app:local true",
])
def test_a_removal_under_any_spelling_ends_the_credit(tmp_path, script):
    found = run_reasons(tmp_path, script, BUILD_FILES)
    assert any("no earlier step of this job built and loaded" in reason for reason in found), found


@pytest.mark.parametrize("script", [
    "docker build -t app -f ops/ok.df ops\ndocker run --rm app:latest true",
    "docker build -t docker.io/library/app:1 -f ops/ok.df ops\ndocker run --rm app:1 true",
    "docker build -t app:1 -f ops/ok.df ops\ndocker run --rm index.docker.io/library/app:1 true",
    "docker build -t app:prep -f ops/ok.df ops\ndocker image prune --all=false -f\ndocker run --rm app:prep true",
    "docker build -t app:local -f ops/ok.df ops\ndocker compose -f ops/compose-build-string.yml down --volumes\n"
    "docker run --rm app:local true",
])
def test_a_build_keeps_its_credit_under_another_spelling(tmp_path, script):
    assert run_reasons(tmp_path, script, BUILD_FILES) == []


# BuildKit drops a first `#!` line before it reads parser directives.
def test_a_shebang_line_does_not_hide_the_syntax_directive():
    text = f"#!/usr/bin/env -S docker build -f\n# syntax=docker/dockerfile:1\nFROM {PINNED}\n"
    found = [finding.reason for finding in pins.check_dockerfile(text, "x.df")]
    assert any("the `# syntax=` frontend `docker/dockerfile:1`" in reason for reason in found), found
    pinned = f"#!/usr/bin/env -S docker build -f\n# syntax=docker/dockerfile:1@sha256:{DIGEST}\nFROM {PINNED}\n"
    assert pins.check_dockerfile(pinned, "x.df") == []


# A buildable compose service's `image:` that is not a string, a compose file
# that is not a mapping, and compose's own YAML tags.
@pytest.mark.parametrize(("script", "why"), [
    ("docker compose -f ops/compose-image-number.yml up --build -d", "has an `image:` this guard cannot read"),
    ("docker compose -f ops/compose-image-bool.yml up --build -d", "has an `image:` this guard cannot read"),
    ("docker compose -f ops/compose-scalar.yml up -d", "is not a mapping of compose keys"),
    ("docker compose -f ops/compose-list.yml up -d", "is not a mapping of compose keys"),
    ("docker compose -f ops/compose-reset-image.yml up -d", "names no image this guard can read"),
    ("docker compose -f ops/compose-deep.yml up -d", "is not YAML this guard can read"),
])
def test_a_compose_file_this_guard_cannot_read_is_named(tmp_path, script, why):
    found = run_reasons(tmp_path, script, ROUND5)
    assert any(why in reason for reason in found), found


def test_compose_reset_and_override_tags_are_read(tmp_path):
    assert run_reasons(tmp_path, "docker compose -f ops/compose-reset.yml up -d", ROUND5) == []


# A job's service may be an image string, and `docker://` names the same image.
@pytest.mark.parametrize(("services", "why"), [
    ("      db: postgres:16\n", "the service 'db' in job 'build' `postgres:16`: its tag can move"),
    ("      db: ${{ matrix.db }}\n", "a ${{ }} expression names it"),
    ("      db:\n        image: docker://postgres:16\n", "`postgres:16`: its tag can move"),
])
def test_a_job_service_written_as_a_string_is_judged(tmp_path, services, why):
    jobs = "jobs:\n  build:\n    runs-on: ubuntu-latest\n    services:\n" + services + "    steps:\n      - run: true\n"
    found = reasons(make_root(tmp_path, "", jobs=jobs))
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize(("node", "why"), [
    ("    services: ${{ fromJSON(inputs.services) }}\n", "the services of job 'build' are not a mapping"),
    ("    services:\n      - postgres:16\n", "the services of job 'build' are not a mapping"),
    ("    services:\n      db: [postgres:16]\n", "the service 'db' in job 'build' is not an image or a mapping"),
])
def test_job_services_this_guard_cannot_read_are_refused(tmp_path, node, why):
    jobs = "jobs:\n  build:\n    runs-on: ubuntu-latest\n" + node + "    steps:\n      - run: true\n"
    found = reasons(make_root(tmp_path, "", jobs=jobs))
    assert any(why in reason for reason in found), found


@pytest.mark.parametrize("node", [
    f"    services:\n      db: {PINNED}\n",
    f"    services:\n      db: docker://{PINNED}\n",
    f"    services:\n      db:\n        image: docker://{PINNED}\n",
    f"    container: docker://{PINNED}\n",
    f"    container:\n      image: docker://{PINNED}\n",
])
def test_a_pinned_job_image_passes_in_every_form_the_runner_reads(tmp_path, node):
    jobs = "jobs:\n  build:\n    runs-on: ubuntu-latest\n" + node + "    steps:\n      - run: true\n"
    assert reasons(make_root(tmp_path, "", jobs=jobs)) == []


# BUILDX_BUILDER counts only outside a comment, and the refusal says what it saw.
def test_buildx_builder_in_a_comment_leaves_a_plain_build_loaded(tmp_path):
    steps = ("      - run: |\n          # BUILDX_BUILDER is not set here\n"
             "          docker build -t app:prep -f ops/ok.df ops\n          docker run --rm app:prep true\n")
    assert reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", steps))) == []


def test_buildx_builder_refusal_names_what_it_saw(tmp_path):
    steps = ("      - run: |\n          docker build -t app:prep -f ops/ok.df ops\n          docker run --rm app:prep true\n"
             "        env:\n          BUILDX_BUILDER: builder\n")
    found = reasons(make_root(tmp_path, "", BUILD_FILES, jobs=image_job("", steps)))
    assert any("names BUILDX_BUILDER outside a comment" in reason for reason in found), found
    assert not any("which this file sets" in reason for reason in found), found


# YAML nested past Python's recursion limit is a finding, never a crash.
def test_deeply_nested_yaml_is_a_finding(tmp_path):
    deep = "[" * 3000 + "]" * 3000
    workflows = tmp_path / ".github" / "workflows"
    workflows.mkdir(parents=True)
    (workflows / "ci.yml").write_text(f"on: push\njobs: {deep}\n", encoding="utf-8")
    assert any("is not YAML this guard can read" in reason for reason in reasons(tmp_path))
    action = {".github/actions/deep/action.yml": f"runs: {deep}\n"}
    found = reasons(make_root(tmp_path / "a", "- uses: ./.github/actions/deep\n", action))
    assert any("is not YAML this guard can read" in reason for reason in found), found


# The registry client itself refuses a redirect: a local server answers 302.
def test_the_registry_client_does_not_follow_a_redirect():
    import http.server
    import threading

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_HEAD(self):
            if self.path == "/moved":
                self.send_response(200)
                self.send_header("Docker-Content-Digest", "sha256:" + "a" * 64)
                self.end_headers()
                return
            self.send_response(302)
            self.send_header("Location", f"http://127.0.0.1:{self.server.server_port}/moved")
            self.end_headers()

        def log_message(self, *args):
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with pytest.raises(RuntimeError, match="redirect"):
            pins._registry_head(f"http://127.0.0.1:{server.server_port}/v2/x/manifests/1", None)
    finally:
        server.shutdown()
        server.server_close()


def test_write_image_reads_its_target_under_any_docker_hub_spelling(tmp_path):
    root = make_root(tmp_path, "", {"ops/Dockerfile.a": f"FROM debian:trixie-slim@sha256:{DIGEST}\n",
                                    "ops/Dockerfile.b": f"FROM docker.io/library/debian:trixie-slim@sha256:{DIGEST}\n"})
    upstream = FakeRegistry({("debian", "trixie"): (DIGEST_C, INDEX),
                             ("docker.io/library/debian", "trixie"): (DIGEST_C, INDEX)})
    assert pins.write_images(upstream, {"docker.io/library/debian": "trixie"}, False, root, out=io.StringIO()) == 2
    assert (root / "ops/Dockerfile.a").read_text() == f"FROM debian:trixie@sha256:{DIGEST_C}\n"
