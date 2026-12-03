"""Moving a lite bank to Docker: the guide the installers' refusal names.

The installers refuse a Docker install beside an initialized lite bank (the
native Docker ownership check, `pseudolife-mcp installer preflight-check`,
tested in rust/shim/src/cli/installer/preflight_tests.rs) and point at
docs/guide/configuration.md#move-a-lite-bank-to-docker; this holds that
section to the complete safe sequence.
"""
import importlib.util
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def test_lite_to_docker_guide_pins_the_complete_safe_sequence():
    doc = (ROOT / "docs/guide/configuration.md").read_text(encoding="utf-8")
    assert "### Move a lite bank to Docker" in doc
    section = doc.split("### Move a lite bank to Docker\n", 1)[1].split("\n### ", 1)[0]
    steps = ["1. Close", "2. Back up", "3. Verify", "4. Preserve", "5. Install", "6. Restore", "7. Verify"]
    positions = [section.index(step) for step in steps]
    assert positions == sorted(positions)
    for required in ("Ctrl-C", "ownership", "postmaster.pid", "pg_ctl", "status", "exit code 3",
                     "attaches", "outside", "--data-dir", "--out", "PG_VERSION", "sibling",
                     "runtimes/", "bin/", "never delete", "ops/install.sh", "ops\\install.ps1",
                     "--apply --backup-file", "--state-archive", "-Apply -BackupFile", "-StateArchive",
                     "until", "verified"):
        assert required in section, required
    assert "pseudolife-mcp stop" not in section
    assert "serve --stop" not in section


def _rust_lite_template() -> str:
    """The native installer's lite refusal as its format string ({bank})."""
    source = (ROOT / "rust/shim/src/cli/installer/preflight.rs").read_text(encoding="utf-8")
    match = re.search(r'"(An initialized lite bank exists at (?:[^"\\]|\\.)*)"', source)
    assert match, "the lite refusal literal moved out of preflight.rs"
    return match.group(1).replace('\\"', '"')


def test_lite_refusal_backs_up_with_the_pip_release_in_both_copies(tmp_path, monkeypatch):
    # #2014 item 2: the native client refuses a lite bank, so the refusal must
    # not tell the user to run `pseudolife-mcp backup` (the native client on
    # PATH) but send the backup to the pip release the guide installs.
    spec = importlib.util.spec_from_file_location(
        "preflight_lite_under_test", ROOT / "ops/preflight_lite.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    bank = tmp_path / "lite"
    (bank / "embedded_pg").mkdir(parents=True)
    (bank / "embedded_pg/PG_VERSION").write_text("18\n", encoding="utf-8")
    monkeypatch.setattr(module, "data_dirs", lambda: [bank])
    message = module.refusal([], configured=False, recorded_volumes=False,
                             port_busy=lambda port: False)
    assert message is not None
    assert "run pseudolife-mcp backup" not in message
    for required in (f"run that virtualenv's pseudolife-mcp backup --data-dir \"{bank}\" --out",
                     "pip release that still opens it", "0.23.x", "own virtualenv",
                     "the native client refuses a lite bank",
                     "configuration.md#move-a-lite-bank-to-docker", "Nothing changed."):
        assert required in message, required
    # The Python copy and the native installer's say the same thing.
    assert message.replace(str(bank), "{bank}") == _rust_lite_template()
