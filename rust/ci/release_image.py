"""Publish the Rust daemon image that was built before the approval, unchanged.

The release builds the image beside the native clients and keeps it as an OCI
archive in a workflow artifact; nothing is published until the maintainer
approves (`.github/workflows/release.yml`). An image index is named by the
sha256 of its bytes, which name every manifest, layer and attestation under
it, so one digest proves the published image is the built one:

    python rust/ci/release_image.py check --archive <tar> --digest <sha256:...>
        refuse an archive that does not hold the image the build reported
    python rust/ci/release_image.py push --archive <tar> --digest <sha256:...> --image <name:tag>
        check it, copy it to the registry with every digest preserved, read
        the tag back, and refuse unless it names that same digest

`push` appends `digest=<the digest the tag serves>` to $GITHUB_OUTPUT. A
repeated push of the same archive changes nothing.
"""
from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys


class Refused(Exception):
    """The image is not the one the release built."""


def digest_of(reference: str) -> str:
    """The digest of what a reference names: the sha256 of its raw index or manifest."""
    raw = subprocess.run(["skopeo", "inspect", "--raw", reference], check=True, stdout=subprocess.PIPE).stdout
    return "sha256:" + hashlib.sha256(raw).hexdigest()


def check(archive: Path, digest: str) -> None:
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise Refused(f"expected the digest the image build reported, got {digest!r}")
    found = digest_of(f"oci-archive:{archive}")
    if found != digest:
        raise Refused(f"the archive holds {found}, not the {digest} the image build reported")
    print(f"the archive holds {digest}")


def push(archive: Path, digest: str, image: str) -> None:
    check(archive, digest)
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
    parser.add_argument("--image")
    args = parser.parse_args(argv)
    if (args.command == "push") != bool(args.image):
        parser.error("push needs --image, and check takes none")
    try:
        if args.command == "check":
            check(args.archive, args.digest)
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
