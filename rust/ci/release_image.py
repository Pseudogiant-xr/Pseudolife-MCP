"""Check native BuildKit archives and publish their manifests under one tag.

Each native job checks its archive before uploading it. The publisher checks
both again against separate job outputs, then writes a new OCI index over
the unchanged manifests and attestations. Only the approved job uses push.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile


PROVENANCE = "https://slsa.dev/provenance/v1"
# The builder whose record `check_provenance` compares with: release.yml's
# BUILDKIT_IMAGE, which tests/test_rust_release_image.py keeps equal. Raise
# both together, then start release.yml by hand on that branch: its
# build-only run checks the new builder's record. Update the form if it is
# refused.
FORM_BUILDKIT = "moby/buildkit:v0.35.2@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c"


class Refused(Exception):
    """The image is not the one the release built."""


ARCHES = ("amd64", "arm64")
INDEX = "application/vnd.oci.image.index.v1+json"


def sha(data: bytes) -> str:
    return "sha256:" + hashlib.sha256(data).hexdigest()


def raw_manifest(reference: str) -> bytes:
    return subprocess.run(["skopeo", "inspect", "--raw", reference], check=True, stdout=subprocess.PIPE).stdout


def verify_published(image: str, digest: str) -> None:
    """Re-read the version tag and both runnable children, including on marker retries."""
    raw = raw_manifest(f"docker://{image}")
    if sha(raw) != digest:
        raise Refused(f"{image} names {sha(raw)}, expected {digest}")
    manifests = json.loads(raw)["manifests"]
    children = [m for m in manifests if m.get("platform") != {"os": "unknown", "architecture": "unknown"}]
    if [m.get("platform") for m in children] != [{"os": "linux", "architecture": arch} for arch in ARCHES]:
        raise Refused(f"{image} must contain exactly linux/amd64 and linux/arm64")
    repository = image.rsplit(":", 1)[0]
    for child in children:
        expected = child["digest"]
        if sha(raw_manifest(f"docker://{repository}@{expected}")) != expected:
            raise Refused(f"{image} does not serve {expected}")


def differences(found: object, expected: object, where: str) -> list[str]:
    """Each place where two JSON values differ, with both values."""
    if found == expected:
        return []
    if isinstance(found, dict) and isinstance(expected, dict):
        return ([f"{where}.{key} is missing" for key in expected.keys() - found.keys()]
                + [f"{where}.{key} is {json.dumps(found[key])}, expected nothing"
                   for key in found.keys() - expected.keys()]
                + [line for key in expected.keys() & found.keys()
                   for line in differences(found[key], expected[key], f"{where}.{key}")])
    if isinstance(found, list) and isinstance(expected, list) and len(found) == len(expected):
        return [line for number, pair in enumerate(zip(found, expected))
                for line in differences(*pair, f"{where}[{number}]")]
    return [f"{where} is {json.dumps(found)}, expected {json.dumps(expected)}"]


def check_provenance(archive: Path, digest: str, image: str, arch: str) -> dict:
    """Require the record `rust-image-build` makes: an index of one Linux
    native image and one attestation of it, whose only statement is a
    provenance that lists exactly that image, once, by name and digest. The
    index, the attestation and the statement are compared whole with that form,
    which was read from the archive of run 51845255416 (26 December 2026, built
    by FORM_BUILDKIT); a BuildKit that writes another one is refused before the
    approval, until this form is updated. The refusal shows the differences in
    all three parts, up to a part that cannot be read. Key order and spacing do
    not count. Only the inside of the statement's predicate is not compared: it
    tells how and in which run the image was built, so it differs in every run."""
    name, _, tag = image.rpartition(":")
    manifest_type = "application/vnd.oci.image.manifest.v1+json"
    wrong: list[str] = []

    def refuse(*lines: str) -> None:
        wrong.extend(lines)
        raise Refused(f"the archive's provenance does not name {image} in the form this release builds: "
                      + "; ".join(wrong) + f" (release.yml builds with {FORM_BUILDKIT}; if that was just "
                      "raised, update the form in rust/ci/release_image.py)")

    def parsed(data: bytes, where: str) -> dict:
        def once(pairs: list) -> dict:
            if len(dict(pairs)) != len(pairs):
                raise ValueError(f"a key is there twice among {[key for key, _ in pairs]}")
            return dict(pairs)
        try:
            # A fraction stays text, so 2.0 is not the 2 that is expected.
            part = json.loads(data.decode("utf-8"), object_pairs_hook=once, parse_float=str)
        except ValueError as error:
            refuse(f"{where} cannot be read: {error}")
        if not isinstance(part, dict):
            refuse(f"{where} is not an object")
        return part

    def descriptor(kind: str, data: bytes) -> dict:
        return {"mediaType": kind, "digest": "sha256:" + hashlib.sha256(data).hexdigest(), "size": len(data)}

    def compare(found: dict, expected: dict, where: str) -> None:
        wrong.extend(sorted(differences(found, expected, where)))

    with tarfile.open(archive) as stream:
        def blob(wanted: object, where: str) -> bytes:
            """The bytes a digest names, without which nothing after it can be read."""
            path = f"blobs/{wanted}".replace(":", "/")
            data = stream.extractfile(path).read() if path in stream.getnames() else b""
            if "sha256:" + hashlib.sha256(data).hexdigest() != wanted:
                refuse(f"{where} is {json.dumps(wanted)}, which names nothing in the archive")
            return data

        def listed(part: dict, key: str, number: int, where: str) -> bytes:
            """The bytes of one entry of the list `key`."""
            entries = part.get(key)
            entry = entries[number] if isinstance(entries, list) and len(entries) > number else None
            if not isinstance(entry, dict) or "digest" not in entry:
                refuse(f"{where}.{key}[{number}].digest is missing")
            return blob(entry["digest"], f"{where}.{key}[{number}].digest")

        index = parsed(blob(digest, "the index"), "index")
        built = listed(index, "manifests", 0, "index")
        attestation = listed(index, "manifests", 1, "index")
        config = parsed(blob(parsed(built, "manifest")["config"]["digest"], "config"), "config")
        compare({key: config.get(key) for key in ("os", "architecture")},
                {"os": "linux", "architecture": arch}, "config")
        manifest = descriptor(manifest_type, built)
        compare(index, {
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [
                {**manifest, "platform": {"architecture": arch, "os": "linux"}},
                {**descriptor(manifest_type, attestation),
                 "annotations": {"vnd.docker.reference.digest": manifest["digest"],
                                 "vnd.docker.reference.type": "attestation-manifest"},
                 "platform": {"architecture": "unknown", "os": "unknown"}},
            ],
        }, "index")
        attested = parsed(attestation, "attestation")
        provenance = listed(attested, "layers", 0, "attestation")
        compare(attested, {
            "schemaVersion": 2,
            "mediaType": manifest_type,
            "artifactType": "application/vnd.docker.attestation.manifest.v1+json",
            "config": {**descriptor("application/vnd.oci.empty.v1+json", b"{}"), "data": "e30="},
            "layers": [{**descriptor("application/vnd.in-toto+json", provenance),
                        "annotations": {"in-toto.io/predicate-type": PROVENANCE}}],
            "subject": manifest,
        }, "attestation")
        statement = parsed(provenance, "statement")
        if isinstance(statement.get("predicate"), dict):
            statement["predicate"] = dict.fromkeys(statement["predicate"], "not compared")
        compare(statement, {
            "_type": "https://in-toto.io/Statement/v1",
            "predicateType": PROVENANCE,
            "subject": [{"name": f"pkg:docker/{name}@{tag}?platform=linux%2F{arch}",
                         "digest": {"sha256": manifest["digest"].removeprefix("sha256:")}}],
            "predicate": {"buildDefinition": "not compared", "runDetails": "not compared"},
        }, "statement")
    if wrong:
        refuse()
    return index


def check(archive: Path, digest: str, image: str, arch: str) -> dict:
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise Refused(f"expected the digest the image build reported, got {digest!r}")
    found = sha(raw_manifest(f"oci-archive:{archive}"))
    if found != digest:
        raise Refused(f"the archive holds {found}, not the {digest} the image build reported")
    index = check_provenance(archive, digest, image, arch)
    print(f"the archive holds {digest}, attested as {image} for linux/{arch}")
    return index


def join(parts: list[dict]) -> dict:
    if [part["manifests"][0]["platform"] for part in parts] != [
            {"architecture": arch, "os": "linux"} for arch in ARCHES]:
        raise Refused("expected one checked archive each for linux/amd64 and linux/arm64")
    return {"schemaVersion": 2, "mediaType": INDEX,
            "manifests": [item for part in parts for item in part["manifests"]]}


def assemble(directory: Path, archives: list[Path], digests: list[str], image: str) -> str:
    """Make an OCI layout. Copy only verified blobs, never extract archive paths."""
    parts = [check(path, digest, image, arch)
             for path, digest, arch in zip(archives, digests, ARCHES, strict=True)]
    data = json.dumps(join(parts), separators=(",", ":")).encode()
    digest = sha(data)
    blobs = directory / "blobs" / "sha256"
    blobs.mkdir(parents=True)
    for archive in archives:
        with tarfile.open(archive) as stream:
            for member in stream:
                if not member.isfile() or not re.fullmatch("blobs/sha256/[0-9a-f]{64}", member.name):
                    continue
                target = blobs / Path(member.name).name
                if target.exists():
                    continue
                hashed = hashlib.sha256()
                with stream.extractfile(member) as source, target.open("xb") as output:
                    while chunk := source.read(1024 * 1024):
                        hashed.update(chunk)
                        output.write(chunk)
                if hashed.hexdigest() != target.name:
                    raise Refused(f"{archive} contains a changed blob {target.name}")
    (blobs / digest[7:]).write_bytes(data)
    (directory / "oci-layout").write_text('{"imageLayoutVersion":"1.0.0"}', encoding="utf-8")
    (directory / "index.json").write_text(json.dumps({
        "schemaVersion": 2, "manifests": [{"mediaType": INDEX, "digest": digest, "size": len(data)}],
    }), encoding="utf-8")
    if sha(raw_manifest(f"oci:{directory}")) != digest:
        raise Refused("the assembled layout does not serve the joined index")
    return digest


def copy_index(directory: Path, destination: str) -> None:
    subprocess.run(["skopeo", "copy", "--all", "--preserve-digests",
                    f"oci:{directory}", destination], check=True)


def publish(directory: Path, image: str, digest: str) -> None:
    copy_index(directory, f"docker://{image}")
    verify_published(image, digest)
    print(f"{image} names {digest}, the checked two-platform index")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("check", "assemble", "push"))
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--digest", required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--arch", choices=ARCHES)
    parser.add_argument("--arm-archive", type=Path)
    parser.add_argument("--arm-digest")
    parser.add_argument("--alias")
    args = parser.parse_args(argv)
    try:
        if args.command == "check":
            if not args.arch:
                parser.error("check requires --arch")
            check(args.archive, args.digest, args.image, args.arch)
        else:
            if not args.arm_archive or args.arm_digest is None:
                parser.error("both native archives and digests are required")
            with tempfile.TemporaryDirectory() as temp:
                directory = Path(temp)
                digest = assemble(directory, [args.archive, args.arm_archive],
                                  [args.digest, args.arm_digest], args.image)
                if args.command == "assemble":
                    # Traverse the whole graph with the publisher's copy flags,
                    # including every layer and attestation, without a registry.
                    with tempfile.TemporaryDirectory() as target:
                        copy_index(directory, f"oci:{target}")
                        if sha(raw_manifest(f"oci:{target}")) != digest:
                            raise Refused("the copied index differs from the assembled one")
                else:
                    publish(directory, args.image, digest)
                    if args.alias:
                        publish(directory, args.alias, digest)
                    if output := os.environ.get("GITHUB_OUTPUT"):
                        with open(output, "a", encoding="utf-8") as stream:
                            stream.write(f"digest={digest}\n")
    except (Refused, subprocess.CalledProcessError, tarfile.TarError, KeyError, ValueError) as refused:
        print(f"refused: {refused}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
