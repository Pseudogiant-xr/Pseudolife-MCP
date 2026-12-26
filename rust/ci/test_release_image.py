"""The image a release publishes after the approval is the one it built before."""
import hashlib
import io
import json
import subprocess
import tarfile

import pytest

import release_image

IMAGE = "ghcr.io/owner/pseudolife-daemon-rust:1.2.3"
SUBJECT = "pkg:docker/ghcr.io/owner/pseudolife-daemon-rust@1.2.3?platform=linux%2Famd64"
OTHER = "sha256:" + "0" * 64


def oci_archive(path, subject=SUBJECT, attested=None, linked=None, also=(), predicate="https://slsa.dev/provenance/v1",
                attestation=True):
    """An OCI archive as BuildKit exports it; returns the digest of its index."""
    blobs = {}

    def add(value):
        data = json.dumps(value).encode()
        blobs["sha256:" + hashlib.sha256(data).hexdigest()] = data
        return "sha256:" + hashlib.sha256(data).hexdigest()

    image = add({"layers": []})
    subjects = [] if subject is None else [
        {"name": subject, "digest": {"sha256": (attested or image).removeprefix("sha256:")}}]
    subjects += [{"name": name, "digest": {"sha256": (digest or image).removeprefix("sha256:")}} for name, digest in also]
    statement = add({"subject": subjects, "predicate": {}})
    manifests = [{"digest": image, "platform": {"os": "linux", "architecture": "amd64"}}]
    if attestation:
        manifests.append({
            "digest": add({"layers": [{"digest": statement,
                                       "annotations": {"in-toto.io/predicate-type": predicate}}]}),
            "annotations": {"vnd.docker.reference.type": "attestation-manifest",
                            "vnd.docker.reference.digest": linked or image}})
    index = add({"manifests": manifests})
    with tarfile.open(path, "w") as stream:
        for digest, data in blobs.items():
            member = tarfile.TarInfo("blobs/" + digest.replace(":", "/"))
            member.size = len(data)
            stream.addfile(member, io.BytesIO(data))
    return index, blobs[index]


class Skopeo:
    """skopeo over one archive and one registry tag; both only as raw bytes."""

    def __init__(self, archive, index, changed_by_registry=None, copy_fails=False):
        self.archive, self.index = archive, index
        self.changed, self.copy_fails = changed_by_registry, copy_fails
        self.tag, self.calls = None, []

    def run(self, command, check, stdout=None):
        assert check is True
        self.calls.append(command[1])
        if command[1] == "copy":
            assert command == ["skopeo", "copy", "--all", "--preserve-digests",
                               f"oci-archive:{self.archive}", f"docker://{IMAGE}"]
            if self.copy_fails:
                raise subprocess.CalledProcessError(1, command)
            self.tag = self.changed or self.index
            return subprocess.CompletedProcess(command, 0)
        assert command[:3] == ["skopeo", "inspect", "--raw"]
        raw = {f"oci-archive:{self.archive}": self.index, f"docker://{IMAGE}": self.tag}[command[3]]
        if raw is None:
            raise subprocess.CalledProcessError(1, command)
        return subprocess.CompletedProcess(command, 0, stdout=raw)


@pytest.fixture
def run(monkeypatch, tmp_path):
    """Run the script on an archive; (exit code, $GITHUB_OUTPUT, skopeo, the built digest)."""
    archive, output = tmp_path / "rust-daemon-image.tar", tmp_path / "output"
    monkeypatch.setenv("GITHUB_OUTPUT", str(output))

    def go(command="push", reported=None, *, changed_by_registry=None, copy_fails=False, leads_with=None, **contents):
        built, index = oci_archive(archive, **contents)
        skopeo = Skopeo(archive, leads_with or index, changed_by_registry, copy_fails)
        monkeypatch.setattr(release_image.subprocess, "run", skopeo.run)
        code = release_image.main([command, "--archive", str(archive), "--image", IMAGE,
                                   "--digest", built if reported is None else reported])
        return code, output.read_text(encoding="utf-8") if output.exists() else None, skopeo, built
    return go


def test_the_built_image_is_pushed_and_its_served_digest_recorded(run):
    code, output, skopeo, built = run()
    assert (code, output) == (0, f"digest={built}\n")
    assert skopeo.tag == skopeo.index and skopeo.calls == ["inspect", "copy", "inspect"]


@pytest.mark.parametrize("command", ["check", "push"])
@pytest.mark.parametrize("reported", [OTHER, "", "0" * 64], ids=["another-image", "no-reported-digest", "bare-hex"])
def test_an_archive_that_is_not_the_built_image_never_reaches_the_registry(run, capsys, command, reported):
    code, output, skopeo, _ = run(command, reported)
    assert (code, output) == (1, None)
    assert "copy" not in skopeo.calls and "refused: " in capsys.readouterr().err


@pytest.mark.parametrize("command", ["check", "push"])
def test_an_archive_that_leads_with_another_image_is_refused(run, capsys, command):
    # It holds the reported image too, but skopeo would copy the other one.
    code, output, skopeo, built = run(command, leads_with=b"another index")
    assert (code, output) == (1, None) and "copy" not in skopeo.calls
    assert f"not the {built} the image build reported" in capsys.readouterr().err


@pytest.mark.parametrize("command", ["check", "push"])
@pytest.mark.parametrize("contents", [
    # What an export without a name leaves (run 51841620237).
    {"subject": None},
    {"subject": SUBJECT.replace("@1.2.3", "@1.2.4")},
    {"subject": SUBJECT.replace("ghcr.io/owner", "ghcr.io/other")},
    {"attested": OTHER},
    # The statement names the image, but is attached to another one.
    {"linked": OTHER},
    {"attested": OTHER, "linked": OTHER},
    # It names the image, and lists something else beside it.
    {"also": [(SUBJECT, None)]},
    {"also": [(SUBJECT, OTHER)]},
    {"also": [(SUBJECT.replace("ghcr.io/owner", "ghcr.io/other"), None)]},
    {"also": [(SUBJECT.replace("@1.2.3", "@1.2.4"), None)]},
    {"predicate": "https://spdx.dev/Document"},
    {"attestation": False},
], ids=["no-subject", "another-version", "another-repository", "another-digest", "linked-to-another",
        "about-another", "named-twice", "right-and-wrong-digest", "a-second-image", "two-versions",
        "not-provenance", "no-attestation"])
def test_an_image_its_provenance_does_not_name_is_refused(run, capsys, command, contents):
    code, output, skopeo, _ = run(command, **contents)
    assert (code, output) == (1, None)
    assert "copy" not in skopeo.calls and f"does not name {IMAGE}" in capsys.readouterr().err


@pytest.mark.parametrize("fault", [{"changed_by_registry": b"re-encoded"}, {"copy_fails": True}],
                         ids=["tag-names-another", "copy-fails"])
def test_a_push_that_changed_or_lost_the_image_records_no_digest(run, fault):
    assert run(**fault)[:2] == (1, None)


@pytest.mark.parametrize("command", ["check", "push"])
@pytest.mark.parametrize("missing", ["--archive", "--digest", "--image"])
def test_an_incomplete_command_is_refused(command, missing, monkeypatch):
    monkeypatch.setattr(release_image.subprocess, "run", lambda *args, **kwargs: pytest.fail("ran skopeo"))
    arguments = {"--archive": "image.tar", "--digest": OTHER, "--image": IMAGE}
    del arguments[missing]
    with pytest.raises(SystemExit) as refused:
        release_image.main([command, *(word for pair in arguments.items() for word in pair)])
    assert refused.value.code == 2


def test_the_check_before_the_approval_pushes_nothing(run):
    code, output, skopeo, _ = run("check")
    assert (code, output) == (0, None) and skopeo.calls == ["inspect"]
