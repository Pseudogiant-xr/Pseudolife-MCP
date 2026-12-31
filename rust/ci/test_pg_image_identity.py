"""The release-side PostgreSQL image check (rust/ci/pg_image_identity.py, #2224)."""
from pathlib import Path
import re

import pytest

import pg_image_identity as pii

ROOT = Path(__file__).resolve().parents[2]

# What the probe printed in the published pseudolife-pg:18-0.28.0 and in
# upstream pgvector's unversioned pg18 tag after its move to Debian 13
# (Linux dev box, 8 December 2026).
BOOKWORM = ("os=debian\nos_version=12\nlibc=glibc 2.36\nicu=libicuuc.so.72\n"
            "pg_major=18\npg_version=18.7-1.pgdg12+2\n")
TRIXIE = ("os=debian\nos_version=13\nlibc=glibc 2.41\nicu=libicuuc.so.76\n"
          "pg_major=18\npg_version=18.7-1.pgdg13+5\n")


def facts(text, **changes):
    found = pii.parse(text)
    found.update(changes)
    return found


def test_the_probe_is_the_one_update_runs():
    """The release refuses exactly what `pseudolife-mcp update` would leave."""
    source = (ROOT / "rust/shim/src/cli/update/postgres.rs").read_text(encoding="utf-8")
    match = re.search(r'pub\(crate\) const IMAGE_FACTS: &str = r#"(.*?)"#;', source)
    assert match, "IMAGE_FACTS not found in postgres.rs"
    assert match.group(1) == pii.IMAGE_FACTS


def test_the_baseline_is_the_line_published_banks_were_created_on():
    published = pii.parse(BOOKWORM)
    assert pii.baseline() == {key: published[key] for key in pii.KEPT}


def test_a_matching_image_passes_with_a_new_minor_and_package_revision():
    # The near miss: PostgreSQL 18.8 and another Debian build of the same
    # glibc keep every collation.
    expected = pii.baseline()
    pii.compare("candidate", facts(BOOKWORM, pg_version="18.8-1.pgdg12+1"), expected)


def test_the_debian_13_image_is_refused_naming_each_change():
    with pytest.raises(pii.Refused) as refused:
        pii.compare("candidate", facts(TRIXIE), pii.baseline())
    message = str(refused.value)
    for part in ("os_version '13'", "libc 'glibc 2.41'", "icu 'libicuuc.so.76'", "#2225"):
        assert part in message


@pytest.mark.parametrize("key, value", [
    ("os", "ubuntu"), ("os_version", "12.1"), ("libc", "glibc 2.37"),
    ("icu", "libicuuc.so.74"), ("pg_major", "19")])
def test_each_kept_fact_refuses_on_its_own(key, value):
    with pytest.raises(pii.Refused, match=key):
        pii.compare("candidate", facts(BOOKWORM, **{key: value}), pii.baseline())


@pytest.mark.parametrize("key", pii.KEPT)
def test_an_unreadable_fact_refuses(key):
    with pytest.raises(pii.Refused, match="could not read"):
        pii.compare("candidate", facts(BOOKWORM, **{key: ""}), pii.baseline())


def test_a_failed_probe_refuses_the_whole_check():
    with pytest.raises(pii.Refused, match="could not read"):
        pii.check(["candidate"], pii.baseline(), read=lambda image: {})


def test_every_image_is_checked_previous_included():
    seen = []

    def probe(image):
        seen.append(image)
        return pii.parse(TRIXIE if image == "previous" else BOOKWORM)

    with pytest.raises(pii.Refused, match="previous"):
        pii.check(["candidate", "previous"], pii.baseline(), read=probe)
    assert seen == ["candidate", "previous"]


def test_the_cli_exits_nonzero_on_a_refusal(monkeypatch, capsys):
    monkeypatch.setattr(pii, "probe", lambda image, docker="docker": pii.parse(TRIXIE))
    assert pii.main(["check", "candidate"]) == 1
    assert "refused:" in capsys.readouterr().err
    monkeypatch.setattr(pii, "probe", lambda image, docker="docker": pii.parse(BOOKWORM))
    assert pii.main(["check", "candidate"]) == 0


def test_a_baseline_missing_a_fact_is_refused(tmp_path):
    path = tmp_path / "identity.json"
    path.write_text('{"facts": {"os": "debian"}}', encoding="utf-8")
    with pytest.raises(pii.Refused, match="must name every one"):
        pii.baseline(path)


def test_previous_arm_probe_is_skipped_only_for_an_amd64_predecessor():
    amd = {"platform": {"os": "linux", "architecture": "amd64"}}
    arm = {"platform": {"os": "linux", "architecture": "arm64"}}
    attestation = {"platform": {"os": "unknown", "architecture": "unknown"}}
    assert not pii.has_previous([amd, attestation], "arm64")
    assert pii.has_previous([amd, attestation], "amd64")
    assert pii.has_previous([amd, attestation, arm, attestation], "arm64")
    for invalid in ([], [arm], [amd, amd], [amd, {}], [amd, arm, arm]):
        with pytest.raises(pii.Refused):
            pii.has_previous(invalid, "arm64")
