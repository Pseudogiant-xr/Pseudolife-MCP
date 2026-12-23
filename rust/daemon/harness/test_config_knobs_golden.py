"""Pin the recorded knob table and exercise the package-free recorder."""
from __future__ import annotations

import hashlib
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import gen_config_knobs  # noqa: E402


def test_committed_config_knob_golden_matches_the_recorded_fixture():
    current = gen_config_knobs.TARGET.read_text(encoding="utf-8")
    digest = hashlib.sha256(current.encode("utf-8")).hexdigest()
    # The controlled snapshot starts with the frozen capture. Review this
    # pin and the native config tests when intentionally updating the fixture.
    # It stays a hand edit, also when a model added to
    # ops/extractor_catalogue.toml moves the Extractor panel's suggestions.
    assert digest == "21158dc34f0b4f3686af3f9aef2f8b9b2705bf8d2220f06ecb458fea254f865a", (
        "rust/daemon/harness/goldens/config-knobs.json changed, and the daemon compiles it in. Review its "
        "diff, and check its recorded sections with the native recorder (gen_config_knobs.py). If the "
        f"change is intended, set this pin by hand to {digest}: the SHA-256 of the file's text with LF "
        "line endings, as this test reads it.")


def test_recorder_cold_import_without_product_package():
    from rust.harness_support.import_blocker import cold_harness_imports

    with cold_harness_imports():
        import gen_config_knobs as recorder

        assert recorder.TARGET.is_file()


@pytest.mark.parametrize("status, stdout, stamp, expected", [
    (0, "test config_io::tests::record_config_knobs ... ok\n", True, 0),
    (0, "test config_io::tests::record_config_knobs ... ok\n", False, 1),
    (0, "running 0 tests\n", False, 1),
    (101, "config-knobs.json differs at line 1\n", False, 101),
])
def test_comparison_launcher_requires_a_current_result(monkeypatch, status, stdout, stamp, expected):
    monkeypatch.setenv("PSEUDOLIFE_DAEMON_MUTANT", "config-read-no-saved")
    monkeypatch.setenv("PL_CONFIG_KNOBS_RESERVED", "1")

    def run(argv, *, env, **kwargs):
        assert argv[1:] == ["--exact", "config_io::tests::record_config_knobs", "--nocapture"]
        assert "PSEUDOLIFE_DAEMON_MUTANT" not in env
        assert "PL_CONFIG_KNOBS_RESERVED" not in env
        golden = gen_config_knobs.TARGET.read_text(encoding="utf-8").encode("utf-8")
        digest = hashlib.sha256(golden).hexdigest() if stamp else "stale"
        return subprocess.CompletedProcess(argv, status, stdout=f"config-knobs.sha256 {digest}\n{stdout}", stderr="")

    monkeypatch.setattr(gen_config_knobs.subprocess, "run", run)
    assert gen_config_knobs.main(["--rust-test-bin", "fixture"]) == expected
