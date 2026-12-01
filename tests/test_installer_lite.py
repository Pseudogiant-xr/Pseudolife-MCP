"""Moving a lite bank to Docker: the guide the installers' refusal names.

The installers refuse a Docker install beside an initialized lite bank (the
native Docker ownership check, `pseudolife-mcp installer preflight-check`,
tested in rust/shim/src/cli/installer/preflight_tests.rs) and point at
docs/guide/configuration.md#move-a-lite-bank-to-docker; this holds that
section to the complete safe sequence.
"""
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
