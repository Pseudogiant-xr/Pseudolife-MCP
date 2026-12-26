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
    which was read from the archive of run 51845255416 (BuildKit v0.35.2, 26
    December 2026); a BuildKit that writes another one is refused before the approval,
    until this form is updated. Only the inside of the statement's predicate is
    not compared: it tells how and in which run the image was built, so it
    differs in every run."""
    name, _, tag = image.rpartition(":")
    manifest_type = "application/vnd.oci.image.manifest.v1+json"

    def refuse(lines: list[str]) -> None:
        raise Refused(f"the archive's provenance does not name {image} in the form this release builds: "
                      + "; ".join(sorted(lines)))

    def parsed(data: bytes) -> dict:
        def once(pairs: list) -> dict:
            if len(dict(pairs)) != len(pairs):
                raise ValueError(f"a key is there twice among {[key for key, _ in pairs]}")
            return dict(pairs)
        return json.loads(data, object_pairs_hook=once)

    def descriptor(kind: str, data: bytes) -> dict:
        return {"mediaType": kind, "digest": "sha256:" + hashlib.sha256(data).hexdigest(), "size": len(data)}

    def require(found: dict, expected: dict, where: str) -> None:
        if lines := differences(found, expected, where):
            refuse(lines)

    with tarfile.open(archive) as stream:
        def blob(wanted: str) -> bytes:
            return stream.extractfile("blobs/" + wanted.replace(":", "/")).read()

        def listed(entries: list, names: list[str], where: str) -> list[bytes]:
            """The bytes of what a list names, which must be as many as `names`."""
            if len(entries) != len(names):
                refuse([f"{where} lists {len(entries)}, expected {len(names)} ({' and '.join(names)})"])
            return [blob(entry["digest"]) for entry in entries]

        index = parsed(blob(digest))
        built, attestation = listed(index["manifests"], ["the image", "its attestation"], "index.manifests")
        manifest = descriptor(manifest_type, built)
        require(index, {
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
        attested = parsed(attestation)
        provenance, = listed(attested["layers"], ["the provenance"], "attestation.layers")
        require(attested, {
            "schemaVersion": 2,
            "mediaType": manifest_type,
            "artifactType": "application/vnd.docker.attestation.manifest.v1+json",
            "config": {**descriptor("application/vnd.oci.empty.v1+json", b"{}"), "data": "e30="},
            "layers": [{**descriptor("application/vnd.in-toto+json", provenance),
                        "annotations": {"in-toto.io/predicate-type": PROVENANCE}}],
            "subject": manifest,
        }, "attestation")
        statement = parsed(provenance)
        statement["predicate"] = {key: "not compared" for key, _ in statement["predicate"].items()}
        require(statement, {
            "_type": "https://in-toto.io/Statement/v1",
            "predicateType": PROVENANCE,
            "subject": [{"name": f"pkg:docker/{name}@{tag}?platform=linux%2Famd64",
                         "digest": {"sha256": manifest["digest"].removeprefix("sha256:")}}],
            "predicate": {"buildDefinition": "not compared", "runDetails": "not compared"},
        }, "statement")


def check(archive: Path, digest: str, image: str) -> None:
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise Refused(f"expected the digest the image build reported, got {digest!r}")
    found = digest_of(f"oci-archive:{archive}")
    if found != digest:
        raise Refused(f"the archive holds {found}, not the {digest} the image build reported")
    try:
        check_provenance(archive, digest, image)
    except (AttributeError, KeyError, TypeError, ValueError, tarfile.TarError) as error:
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
