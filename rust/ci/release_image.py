"""Publish the Rust daemon image that was built before the approval, unchanged.

The release builds the image beside the native clients and keeps it as an OCI
archive in a workflow artifact; nothing is published until the maintainer
approves (`.github/workflows/release.yml`). An image index is named by the
sha256 of its bytes, which name every manifest, layer and attestation under
it, so one digest proves the published image is the built one:

    python rust/ci/release_image.py check --archive <tar> --digest <sha256:...> --image <name:tag>
        refuse an archive that does not hold the image the build reported, or
        whose provenance record has any other form than that build makes
    python rust/ci/release_image.py push --archive <tar> --digest <sha256:...> --image <name:tag>
        check it, copy it to the registry with every digest preserved, read
        the tag back, and refuse unless it names that same digest

`push` appends `digest=<the digest the tag serves>` to $GITHUB_OUTPUT. A
repeated push of the same archive changes nothing.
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


PROVENANCE = "https://slsa.dev/provenance/v1"
# The builder whose record `check_provenance` compares with: release.yml's
# BUILDKIT_IMAGE, which tests/test_rust_release_image.py keeps equal. Raise
# both together, then start release.yml by hand on that branch: its
# build-only run checks the new builder's record. Update the form if it is
# refused.
FORM_BUILDKIT = "moby/buildkit:v0.35.2@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c"


class Refused(Exception):
    """The image is not the one the release built."""


def digest_of(reference: str) -> str:
    """The digest of what a reference names: the sha256 of its raw index or manifest."""
    raw = subprocess.run(["skopeo", "inspect", "--raw", reference], check=True, stdout=subprocess.PIPE).stdout
    return "sha256:" + hashlib.sha256(raw).hexdigest()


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


def check_provenance(archive: Path, digest: str, image: str) -> None:
    """Require the record `rust-image-build` makes: an index of one Linux
    x86_64 image and one attestation of it, whose only statement is a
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
        manifest = descriptor(manifest_type, built)
        compare(index, {
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [
                {**manifest, "platform": {"architecture": "amd64", "os": "linux"}},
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
            "subject": [{"name": f"pkg:docker/{name}@{tag}?platform=linux%2Famd64",
                         "digest": {"sha256": manifest["digest"].removeprefix("sha256:")}}],
            "predicate": {"buildDefinition": "not compared", "runDetails": "not compared"},
        }, "statement")
    if wrong:
        refuse()


def check(archive: Path, digest: str, image: str) -> None:
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise Refused(f"expected the digest the image build reported, got {digest!r}")
    found = digest_of(f"oci-archive:{archive}")
    if found != digest:
        raise Refused(f"the archive holds {found}, not the {digest} the image build reported")
    try:
        check_provenance(archive, digest, image)
    except tarfile.TarError as error:
        raise Refused(f"the archive's provenance cannot be read ({error!r})") from error
    print(f"the archive holds {digest}, attested as {image}")


def push(archive: Path, digest: str, image: str) -> None:
    check(archive, digest, image)
    # --all takes the provenance attestation along with the image;
    # --preserve-digests fails rather than change a byte of either.
    subprocess.run(["skopeo", "copy", "--all", "--preserve-digests",
                    f"oci-archive:{archive}", f"docker://{image}"], check=True)
    found = digest_of(f"docker://{image}")
    if found != digest:
        raise Refused(f"{image} names {found}, not the {digest} that was built")
    print(f"{image} names {digest}, the image that was built")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=("check", "push"))
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--digest", required=True)
    parser.add_argument("--image", required=True)
    args = parser.parse_args(argv)
    try:
        if args.command == "check":
            check(args.archive, args.digest, args.image)
        else:
            push(args.archive, args.digest, args.image)
            if output := os.environ.get("GITHUB_OUTPUT"):
                with open(output, "a", encoding="utf-8") as stream:
                    stream.write(f"digest={args.digest}\n")
    except (Refused, subprocess.CalledProcessError) as refused:
        print(f"refused: {refused}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
