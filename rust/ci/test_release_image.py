"""The image a release publishes after the approval is the one it built before."""
import hashlib
from pathlib import Path
import subprocess

import pytest

import release_image

INDEX = b'{"schemaVersion":2,"manifests":["image","attestation"]}'
DIGEST = "sha256:" + hashlib.sha256(INDEX).hexdigest()
OTHER = "sha256:" + "0" * 64
ARCHIVE, IMAGE = Path("rust-daemon-image.tar"), "ghcr.io/owner/pseudolife-daemon-rust:1.2.3"


class Skopeo:
    """skopeo over one archive and one registry tag; both only as raw bytes."""

    def __init__(self, archive=INDEX, changed_by_registry=None, copy_fails=False):
        self.archive, self.changed, self.copy_fails = archive, changed_by_registry, copy_fails
        self.tag, self.calls = None, []

    def run(self, command, check, stdout=None):
        assert check is True
        self.calls.append(command[1])
        if command[1] == "copy":
            assert command == ["skopeo", "copy", "--all", "--preserve-digests",
                               f"oci-archive:{ARCHIVE}", f"docker://{IMAGE}"]
            if self.copy_fails:
                raise subprocess.CalledProcessError(1, command)
            self.tag = self.changed or self.archive
            return subprocess.CompletedProcess(command, 0)
        assert command[:3] == ["skopeo", "inspect", "--raw"]
        raw = {f"oci-archive:{ARCHIVE}": self.archive, f"docker://{IMAGE}": self.tag}[command[3]]
        if raw is None:
            raise subprocess.CalledProcessError(1, command)
        return subprocess.CompletedProcess(command, 0, stdout=raw)


@pytest.fixture
def run(monkeypatch, tmp_path):
    output = tmp_path / "output"
    monkeypatch.setenv("GITHUB_OUTPUT", str(output))

    def go(skopeo, digest, command="push"):
        monkeypatch.setattr(release_image.subprocess, "run", skopeo.run)
        image = ["--image", IMAGE] if command == "push" else []
        code = release_image.main([command, "--archive", str(ARCHIVE), "--digest", digest, *image])
        return code, output.read_text(encoding="utf-8") if output.exists() else None
    return go


def test_the_built_image_is_pushed_and_its_served_digest_recorded(run):
    skopeo = Skopeo()
    assert run(skopeo, DIGEST) == (0, f"digest={DIGEST}\n")
    assert skopeo.tag == INDEX and skopeo.calls == ["inspect", "copy", "inspect"]


@pytest.mark.parametrize("command", ["check", "push"])
@pytest.mark.parametrize("archive, digest", [
    (b"another image", DIGEST), (INDEX, OTHER), (INDEX, ""), (INDEX, DIGEST.removeprefix("sha256:")),
], ids=["another-archive", "another-digest", "no-reported-digest", "bare-hex"])
def test_an_archive_that_is_not_the_built_image_never_reaches_the_registry(run, capsys, command, archive, digest):
    skopeo = Skopeo(archive)
    assert run(skopeo, digest, command) == (1, None)
    assert "copy" not in skopeo.calls and "refused: " in capsys.readouterr().err


@pytest.mark.parametrize("skopeo", [Skopeo(changed_by_registry=b"re-encoded"), Skopeo(copy_fails=True)],
                         ids=["tag-names-another", "copy-fails"])
def test_a_push_that_changed_or_lost_the_image_records_no_digest(run, skopeo):
    assert run(skopeo, DIGEST) == (1, None)


def test_the_check_before_the_approval_pushes_nothing(run):
    skopeo = Skopeo()
    assert run(skopeo, DIGEST, "check") == (0, None)
    assert skopeo.calls == ["inspect"]


@pytest.mark.parametrize("arguments", [["push"], ["check", "--image", IMAGE]])
def test_only_a_push_names_an_image(arguments):
    with pytest.raises(SystemExit):
        release_image.main([*arguments, "--archive", str(ARCHIVE), "--digest", DIGEST])
