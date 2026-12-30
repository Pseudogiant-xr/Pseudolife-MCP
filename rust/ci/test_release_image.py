"""The image a release publishes after the approval is the one it built before."""
import copy
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile

import pytest

import release_image

IMAGE = "ghcr.io/owner/pseudolife-daemon-rust:1.2.3"
SUBJECT = "pkg:docker/ghcr.io/owner/pseudolife-daemon-rust@1.2.3?platform=linux%2Famd64"
OTHER = "sha256:" + "0" * 64
PARTS = ("statement", "attestation", "index")


def oci_archive(path, edit=None, encode=json.dumps, index_as=None, arch="amd64"):
    """An OCI archive in the form of the one hosted run 51845255416 made;
    returns the digest of its index and the index. `edit(part, value)` may
    change each part of the provenance record before the next one names it."""
    blobs = {}

    def add(kind, value, part=None):
        if part and edit:
            edit(part, value)
        data = (encode if part else json.dumps)(value).encode()
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        blobs[digest] = data
        return {"mediaType": kind, "digest": digest, "size": len(data)}

    manifest = "application/vnd.oci.image.manifest.v1+json"
    config = add("application/vnd.oci.image.config.v1+json", {"architecture": arch, "os": "linux"})
    image = add(manifest, {"layers": [], "config": config})
    statement = add("application/vnd.in-toto+json", {
        "_type": "https://in-toto.io/Statement/v1",
        "predicateType": "https://slsa.dev/provenance/v1",
        "subject": [{"name": SUBJECT.replace("amd64", arch), "digest": {"sha256": image["digest"].removeprefix("sha256:")}}],
        "predicate": {"buildDefinition": {"buildType": "docker"}, "runDetails": {"builder": {"id": "run 1"}}},
    }, "statement")
    attestation = add(manifest, {
        "schemaVersion": 2,
        "mediaType": manifest,
        "artifactType": "application/vnd.docker.attestation.manifest.v1+json",
        "config": {**add("application/vnd.oci.empty.v1+json", {}), "data": "e30="},
        "layers": [{**statement, "annotations": {"in-toto.io/predicate-type": "https://slsa.dev/provenance/v1"}}],
        "subject": dict(image),
    }, "attestation")
    index = add("application/vnd.oci.image.index.v1+json", {
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [
            {**image, "platform": {"architecture": arch, "os": "linux"}},
            {**attestation,
             "annotations": {"vnd.docker.reference.digest": image["digest"],
                             "vnd.docker.reference.type": "attestation-manifest"},
             "platform": {"architecture": "unknown", "os": "unknown"}},
        ],
    }, "index")["digest"]
    with tarfile.open(path, "w") as stream:
        for digest, data in blobs.items():
            digest = index_as if index_as and digest == index else digest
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
        ref = command[-1]
        if command[1] == "copy":
            assert command[:-1] == ["skopeo", "copy", "--all", "--preserve-digests", f"oci:{self.directory}"]
            if ref.startswith("oci:"):
                import shutil

                shutil.copytree(self.directory, Path(ref[4:]), dirs_exist_ok=True)
                return subprocess.CompletedProcess(command, 0)
            assert ref == f"docker://{IMAGE}"
            if self.copy_fails:
                raise subprocess.CalledProcessError(1, command)
            self.tag = self.changed or self.joined
            return subprocess.CompletedProcess(command, 0)
        assert command[:3] == ["skopeo", "inspect", "--raw"]
        if ref.startswith("oci:"):
            self.directory = Path(ref[4:])
            self.blobs = self.directory / "blobs/sha256"
            digest = json.loads((self.directory / "index.json").read_bytes())["manifests"][0]["digest"]
            raw = self.joined = (self.blobs / digest[7:]).read_bytes()
        elif ref.startswith("oci-archive:"):
            raw = self.index if ref == f"oci-archive:{self.archive}" else self.arm
        elif ref == f"docker://{IMAGE}":
            raw = self.tag
        else:
            raw = (self.blobs / ref.split("@sha256:")[1]).read_bytes()
        return subprocess.CompletedProcess(command, 0, stdout=raw)


@pytest.fixture
def run(monkeypatch, tmp_path):
    """Run the script on an archive; (exit code, $GITHUB_OUTPUT, skopeo, the built digest)."""
    archive, output = tmp_path / "rust-daemon-image.tar", tmp_path / "output"
    monkeypatch.setenv("GITHUB_OUTPUT", str(output))

    def go(command="push", reported=None, *, changed_by_registry=None, copy_fails=False, leads_with=None, **contents):
        built, index = oci_archive(archive, **contents)
        skopeo = Skopeo(archive, leads_with or index, changed_by_registry, copy_fails)
        arm = tmp_path / "arm.tar"
        arm_digest, skopeo.arm = oci_archive(arm, arch="arm64")
        extra = (["--arch", "amd64"] if command == "check" else
                 ["--arm-archive", str(arm), "--arm-digest", arm_digest])
        monkeypatch.setattr(release_image.subprocess, "run", skopeo.run)
        code = release_image.main([command, *extra, "--archive", str(archive), "--image", IMAGE,
                                   "--digest", built if reported is None else reported])
        return code, output.read_text(encoding="utf-8") if output.exists() else None, skopeo, built
    return go


def test_the_built_image_is_pushed_and_its_served_digest_recorded(run):
    code, output, skopeo, built = run()
    assert (code, output) == (0, f"digest={release_image.sha(skopeo.joined)}\n")
    assert skopeo.tag == skopeo.joined
    assert json.loads(skopeo.tag)["manifests"] == (
        json.loads(skopeo.index)["manifests"] + json.loads(skopeo.arm)["manifests"])
    assert skopeo.calls == ["inspect"] * 3 + ["copy"] + ["inspect"] * 3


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


def renamed(old, new):
    return lambda part, value: part == "statement" and value["subject"][0].update(name=SUBJECT.replace(old, new))


def also(name, digest=None):
    def edit(part, value):
        if part == "statement":
            own = value["subject"][0]["digest"]
            value["subject"].append({"name": name, "digest": {"sha256": digest} if digest else own})
    return edit


def linked_to_another(part, value):
    if part == "index":
        value["manifests"][1]["annotations"]["vnd.docker.reference.digest"] = OTHER


@pytest.mark.parametrize("command", ["check", "push"])
@pytest.mark.parametrize("edit, shown", [
    # What an export without a name leaves (run 51841620237).
    (lambda part, value: part == "statement" and value["subject"].clear(), "statement.subject is [], expected [{"),
    (renamed("@1.2.3", "@1.2.4"), '@1.2.4?platform=linux%2Famd64", expected "pkg:docker/'),
    (renamed("ghcr.io/owner", "ghcr.io/other"), "statement.subject[0].name is "),
    (renamed("?", "?digest=sha256%3A" + "0" * 64 + "&"), "statement.subject[0].name is "),
    (renamed("amd64", "arm64"), "statement.subject[0].name is "),
    (lambda part, value: part == "statement" and value["subject"][0].update(digest={"sha256": "0" * 64}),
     "statement.subject[0].digest.sha256 is "),
    (lambda part, value: part == "statement" and value["subject"][0].update(uri="pkg:docker/another"),
     'statement.subject[0].uri is "pkg:docker/another", expected nothing'),
    (also(SUBJECT), "statement.subject is [{"),
    (also(SUBJECT, "0" * 64), "statement.subject is [{"),
    (also(SUBJECT.replace("ghcr.io/owner", "ghcr.io/other")), "statement.subject is [{"),
    (also(SUBJECT.replace("@1.2.3", "@1.2.4")), "statement.subject is [{"),
    (lambda part, value: part == "attestation" and value["subject"].update(digest=OTHER),
     "attestation.subject.digest is "),
    (linked_to_another, "index.manifests[1].annotations.vnd.docker.reference.digest is "),
    (lambda part, value: part == "attestation" and value["layers"].append(value["layers"][0]),
     "attestation.layers is [{"),
    (lambda part, value: part == "index" and value["manifests"].append(value["manifests"][1]),
     "index.manifests is [{"),
    (lambda part, value: part == "index" and value["manifests"].pop(),
     "index.manifests[1].digest is missing"),
], ids=["no-subject", "another-version", "another-repository", "digest-in-the-name", "another-platform",
        "another-digest", "another-in-a-new-field", "named-twice", "right-and-wrong-digest", "a-second-image",
        "two-versions", "attestation-of-another", "linked-to-another", "two-statements", "two-attestations",
        "no-attestation"])
def test_a_record_that_names_anything_but_the_image_is_refused_and_shown(run, capsys, command, edit, shown):
    code, output, skopeo, _ = run(command, edit=edit)
    assert (code, output) == (1, None) and "copy" not in skopeo.calls
    message = capsys.readouterr().err
    assert f"does not name {IMAGE} in the form this release builds: " in message and shown in message


def places(value, path=()):
    """The path of every value in a part of the record, but not inside its predicate."""
    yield path
    if path[-2:-1] != ("predicate",) and isinstance(value, (dict, list)):
        for key in value if isinstance(value, dict) else range(len(value)):
            yield from places(value[key], (*path, key))


def test_every_place_of_the_record_is_compared_and_shown(run, tmp_path, capsys):
    """Change, remove and add something at each place: no field is exempt
    because nobody thought of it, and the refusal says where to look."""
    record = {}
    oci_archive(tmp_path / "form.tar", lambda part, value: record.update({part: copy.deepcopy(value)}))
    accepted, tried = [], 0
    for part in PARTS:
        for path in places(record[part]):
            for change in ("change", "fraction", "remove", "add"):
                applied = []

                def edit(at, value):
                    if at != part:
                        return
                    *parents, last = ("root", *path)
                    holder = {"root": value}
                    for key in parents:
                        holder = holder[key]
                    if change == "add" and isinstance(holder[last], dict):
                        holder[last]["new"] = OTHER
                    elif change == "add" and isinstance(holder[last], list):
                        holder[last].append(copy.deepcopy(holder[last][0]))
                    elif change == "remove" and path:
                        del holder[last]
                    elif change == "fraction" and isinstance(holder[last], int):
                        holder[last] = float(holder[last])
                    elif change == "change" and not isinstance(holder[last], (dict, list)):
                        holder[last] = holder[last] + 1 if isinstance(holder[last], int) else holder[last] + "x"
                    else:
                        return
                    applied.append(path)
                # What is inside the two halves of the predicate differs in every run.
                inside = "predicate" in path[:-1]
                code = run("check", edit=edit)[0]
                near = part + "".join(f"[{key}]" if isinstance(key, int) else f".{key}"
                                      for key in (path if change in ("add", "fraction") else path[:-1]))
                if applied and not (inside and change != "remove"):
                    tried += 1
                    if code != 1 or near not in capsys.readouterr().err.partition("this release builds: ")[2]:
                        accepted.append((part, path, change))
    assert not accepted
    assert tried == 106  # so a walk that stops early is noticed


def test_what_the_predicate_says_of_the_run_is_not_compared(run):
    # A release event writes other details there than a build-only run.
    def edit(part, value):
        if part == "statement":
            value["predicate"]["buildDefinition"]["internalParameters"] = {"github_event_name": "release"}
            value["predicate"]["runDetails"]["builder"]["id"] = "run 2"
    assert run("check", edit=edit)[0] == 0


def test_a_refusal_shows_the_differences_of_every_part(run, capsys):
    # A new BuildKit may change more than one; one refused release shows all.
    assert run("check", edit=lambda part, value: value.update(new=part))[0] == 1
    message = capsys.readouterr().err
    assert all(f'{part}.new is "{part}", expected nothing' in message for part in PARTS)


def test_an_index_under_another_digest_is_refused(run, capsys):
    # skopeo may follow the digest to another file of the archive than this script read.
    other = "sha256:" + hashlib.sha256(b"another index").hexdigest()
    assert run("check", other, leads_with=b"another index", index_as=other)[0] == 1
    assert "the index is " in capsys.readouterr().err


@pytest.mark.parametrize("command", ["check", "push"])
def test_a_key_written_twice_is_refused(run, capsys, command):
    # A reader that takes the first one would see the other image.
    def encode(value):
        return json.dumps(value).replace('"subject": [', '"subject": [{"name": "another"}], "subject": [')
    code, output, skopeo, _ = run(command, encode=encode)
    assert (code, output) == (1, None) and "copy" not in skopeo.calls
    assert "statement cannot be read: a key is there twice" in capsys.readouterr().err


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


def test_joint_index_keeps_each_native_manifest_and_attestation(tmp_path):
    parts = []
    for arch in ("amd64", "arm64"):
        path = tmp_path / f"{arch}.tar"
        digest, raw = oci_archive(path, arch=arch)
        assert release_image.check_provenance(path, digest, IMAGE, arch) == json.loads(raw)
        parts.append(json.loads(raw))
        with pytest.raises(release_image.Refused):
            release_image.check_provenance(path, digest, IMAGE, "arm64" if arch == "amd64" else "amd64")
    joined = release_image.join(parts)
    assert joined["manifests"] == parts[0]["manifests"] + parts[1]["manifests"]
    for damaged in (parts[:1], parts[::-1], [parts[0], parts[0]]):
        with pytest.raises(release_image.Refused):
            release_image.join(damaged)


@pytest.mark.parametrize("damage", ["missing", "duplicate", "other-os", "wrong-index", "missing-child"])
def test_readiness_checks_the_served_index_and_each_child(monkeypatch, damage):
    manifests = [{"platform": {"architecture": arch, "os": "linux"},
                  "digest": "sha256:" + hashlib.sha256(arch.encode()).hexdigest()}
                 for arch in ("amd64", "arm64")]
    if damage == "missing":
        manifests.pop()
    elif damage == "duplicate":
        manifests.append(manifests[0])
    elif damage == "other-os":
        manifests[1]["platform"]["os"] = "windows"
    raw = json.dumps({"manifests": manifests}).encode()
    found = "sha256:" + hashlib.sha256(raw).hexdigest()
    def read(ref):
        if ref == f"docker://{IMAGE}":
            return raw
        return b"amd64" if ref.endswith(manifests[0]["digest"]) or damage == "missing-child" else b"arm64"
    monkeypatch.setattr(release_image, "raw_manifest", read)
    with pytest.raises(release_image.Refused):
        release_image.verify_published(IMAGE, OTHER if damage == "wrong-index" else found)
    if damage == "wrong-index":
        release_image.verify_published(IMAGE, found)


def test_dispatch_exercises_digest_preserving_copy_entirely_offline(run):
    code, output, skopeo, _ = run("assemble")
    assert (code, output) == (0, None)
    assert skopeo.calls == ["inspect"] * 3 + ["copy", "inspect"]
    assert skopeo.tag is None
