"""The YAML reader of ``coordination-recovery`` compared with PyYAML.

Each file goes through ``coordination-recovery recover`` without
``--confirm-daemon-stopped``, so the command ends before it looks for a bank,
always with exit 1 and an empty stdout. Only stderr tells a refused, an enabled
and a disabled file apart, so every case compares the whole of it.
Set PSEUDOLIFE_SENT_YAML_BIN to the freshly built pseudolife-stdio executable.
"""
import os
from pathlib import Path
import subprocess

import pytest
import yaml


REFUSAL = ("coordination recovery failed; keep coordination disabled and inspect private state "
           "before retrying. Credentials were not printed.\n")
ENABLED = ("coordination recovery: coordination must be disabled in the daemon configuration: "
           "set coordination.enabled: false\n")
DISABLED = ("coordination recovery: stop the daemon and adapters, "
            "then pass --confirm-daemon-stopped\n")
# sent_yaml_mutants.py names these cases by position.
REFUSED = [
    "coordination:\n  enabled: \ttrue\n",
    "coordination:\n  enabled: true\t# comment\n",
    "coordination:\n\tenabled: true\n",
    "coordination: {enabled:\ttrue}\n",
    "coordination: {enabled: true,\tallowed_principals: []}\n",
    "ignored: a\tb\n",
    "ignored: \"quoted\"\t# comment\n",
    "ignored: &deny.name {enabled: false}\ncoordination: *deny.name\n",
    "ignored: &deny/alias {enabled: false}\ncoordination: *deny/alias\n",
    "ignored: &雪 {enabled: false}\ncoordination: *雪\n",
    "ignored: &deny+alias {enabled: false}\n",
    "ignored: &deny_name-1 {}\ncoordination: *deny_name-1.extra\n",
    "ignored: |\n\ta\n",
    "ignored: |\n  a\n\t\n",
]
ACCEPTED = [
    "coordination:\n  enabled: true\n",
    "ignored: \"a\tb\"\n",
    "ignored: 'a\tb'\n",
    "ignored: \"a\\tb\"\n",
    "ignored: |\n  a\tb\n",
    "ignored: >\n  a\tb\n",
    "ignored: text # comment\twith tab\n",
    "# comment\twith tab\ncoordination: {}\n",
    "coordination: &deny_name-1 {enabled: false}\n",
    "ignored: &deny_name-1 {enabled: false}\ncoordination: *deny_name-1\n",
    "ignored: '雪\ttext'\ncoordination: {enabled: false}\n",
    "ignored: '\ue000\ttext'\n",
    "ignored: \"a\n  \tb\"\n",
    "ignored: |\n  \ta\n",
    "ignored: >\n  a\n  \tb\n",
]
DEFERRED = [
    "ignored: 'a\n\tb'\n",  # yaml-rust2 rejects quoted continuation indentation.
    'ignored: "a\n\tb"\n',
    "a: &x:y b\n",  # PyYAML ends the anchor at ':', unlike yaml-rust2.
]


def recovery_message(folder, text):
    """The command's whole stderr for one configuration file."""
    binary = Path(os.environ["PSEUDOLIFE_SENT_YAML_BIN"]).resolve(strict=True)
    config = folder / "config.yaml"
    config.write_text(text, encoding="utf-8")
    home = folder / "home"
    home.mkdir()
    # Nothing of the machine's own settings reaches the command.
    env = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT", "WINDIR") if name in os.environ}
    env.update({name: str(home) for name in (
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
        "TMP", "TEMP", "TMPDIR")})
    result = subprocess.run(
        [str(binary), "coordination-recovery", "recover", "--config", str(config)],
        cwd=folder, env=env, stdin=subprocess.DEVNULL, capture_output=True,
        text=True, encoding="utf-8", timeout=30, check=False)
    assert (result.returncode, result.stdout) == (1, "")
    assert list(home.rglob("*")) == []
    return result.stderr


def enabled(text):
    """What PyYAML reads as coordination.enabled; a missing one means true."""
    return yaml.safe_load(text).get("coordination", {}).get("enabled", True)


@pytest.mark.parametrize("text", REFUSED + DEFERRED,
                         ids=[f"refusal-{i}" for i in range(len(REFUSED + DEFERRED))])
def test_scanner_refusals(tmp_path, text):
    if text in DEFERRED:
        assert isinstance(yaml.safe_load(text), dict)
    else:
        with pytest.raises(yaml.YAMLError):
            yaml.safe_load(text)
    assert recovery_message(tmp_path, text) == REFUSAL


@pytest.mark.parametrize("text", ACCEPTED)
def test_string_tabs_comments_and_canonical_anchors(tmp_path, text):
    assert recovery_message(tmp_path, text) == (ENABLED if enabled(text) else DISABLED)


def test_accepted_files_hold_both_values():
    assert {enabled(text) for text in ACCEPTED} == {True, False}
