"""Publish the Rust daemon image that was built before the approval, unchanged.

The release builds the image beside the native clients and keeps it as an OCI
archive in a workflow artifact; nothing is published until the maintainer
approves (`.github/workflows/release.yml`). An image index is named by the
sha256 of its bytes, which name every manifest, layer and attestation under
it, so one digest proves the published image is the built one:

    python rust/ci/release_image.py check --archive <tar> --digest <sha256:...> --image <name:tag>
        refuse an archive that does not hold the image the build reported, or
        whose provenance attestation does not name it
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


# The predicate type of a provenance statement, before its version.
PROVENANCE = "https://slsa.dev/provenance/"


class Refused(Exception):
    """The image is not the one the release built."""


def digest_of(reference: str) -> str:
    """The digest of what a reference names: the sha256 of its raw index or manifest."""
    raw = subprocess.run(["skopeo", "inspect", "--raw", reference], check=True, stdout=subprocess.PIPE).stdout
    return "sha256:" + hashlib.sha256(raw).hexdigest()


def check_provenance(archive: Path, digest: str, image: str) -> None:
    """Require, for every image in the archive, an attestation linked to it
    whose provenance lists exactly that image, once, by name and digest. The
    platform a subject's name ends in is not compared: the digest decides. A
    push writes the subject from the tag; an export into an archive leaves it
    empty unless it is given a name."""
    name, _, tag = image.rpartition(":")
    with tarfile.open(archive) as stream:
        def blob(wanted: str) -> dict:
            return json.load(stream.extractfile("blobs/" + wanted.replace(":", "/")))

        attested, images = set(), set()
        for entry in blob(digest)["manifests"]:
            notes = entry.get("annotations", {})
            if notes.get("vnd.docker.reference.type") != "attestation-manifest":
                images.add(entry["digest"])
                continue
            # The image this attestation belongs to; what it says of another
            # one does not count.
            linked = notes["vnd.docker.reference.digest"]
            for layer in blob(entry["digest"])["layers"]:
                if not layer.get("annotations", {}).get("in-toto.io/predicate-type", "").startswith(PROVENANCE):
                    continue
                subjects = [(subject["name"].split("?")[0], subject["digest"])
                            for subject in blob(layer["digest"])["subject"]]
                if subjects != [(f"pkg:docker/{name}@{tag}", {"sha256": linked.removeprefix("sha256:")})]:
                    raise Refused(f"the archive's provenance does not name {image} alone: "
                                  f"for {linked} it lists {subjects}")
                attested.add(linked)
    if not images or attested != images:
        raise Refused(f"the archive's provenance does not name {image} for every image it holds")


def check(archive: Path, digest: str, image: str) -> None:
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise Refused(f"expected the digest the image build reported, got {digest!r}")
    found = digest_of(f"oci-archive:{archive}")
    if found != digest:
        raise Refused(f"the archive holds {found}, not the {digest} the image build reported")
    try:
        check_provenance(archive, digest, image)
    except (KeyError, TypeError, ValueError, tarfile.TarError) as error:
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
