"""Refuse a PostgreSQL image that would move banks onto other collations.

A bank's text indexes are sorted by the C library (and ICU) its cluster was
created with; PostgreSQL on another glibc reads them in another order and can
corrupt them without an error (issue #2224). Every release recreates hosts'
PostgreSQL on the release's image, so the release workflow checks the image
before tagging it:

    python rust/ci/pg_image_identity.py check <candidate> [<previous> ...]

The release runs this check independently on each native runner. The
``previous`` command checks its candidate and returns the previous index
digest for the caller to pull and probe if that architecture was present.

Each image is run (``docker run --pull never``: pull them first) with the
same probe `pseudolife-mcp update` runs before it moves a host
(``IMAGE_FACTS`` in ``rust/shim/src/cli/update/postgres.rs``), and must
report exactly the OS release, C library, ICU library and PostgreSQL major in
``ops/pg-image-identity.json``. A minor PostgreSQL release or a Debian
package revision changes none of them. A fact the probe cannot read refuses.
Moving banks to another line (Debian 13, issue #2225) is a migration, and
that migration changes the baseline file and, for its first release, the
previous image this compares against.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
BASELINE = ROOT / "ops" / "pg-image-identity.json"

# Kept byte-identical to IMAGE_FACTS in rust/shim/src/cli/update/postgres.rs
# (test_pg_image_identity.py compares them).
IMAGE_FACTS = (
    '. /etc/os-release 2>/dev/null; echo "os=${ID:-}"; echo "os_version=${VERSION_ID:-}"; '
    'echo "libc=$(getconf GNU_LIBC_VERSION 2>/dev/null)"; '
    'echo "icu=$(ldd "/usr/lib/postgresql/$PG_MAJOR/bin/postgres" 2>/dev/null | '
    "sed -n 's/^[[:space:]]*\\(libicuuc\\.so\\.[0-9][0-9]*\\).*/\\1/p' | head -n 1)\"; "
    'echo "pg_major=${PG_MAJOR:-}"; echo "pg_version=${PG_VERSION:-}"'
)
KEPT = ("os", "os_version", "libc", "icu", "pg_major")


class Refused(Exception):
    """The image would change what a bank's cluster depends on."""


def parse(out: str) -> dict[str, str]:
    facts = {}
    for line in out.splitlines():
        key, sep, value = line.strip().partition("=")
        if sep and (key in KEPT or key == "pg_version"):
            facts[key] = value.strip()
    return facts


def baseline(path: Path = BASELINE) -> dict[str, str]:
    facts = json.loads(path.read_text(encoding="utf-8"))["facts"]
    if set(facts) != set(KEPT) or not all(isinstance(v, str) and v for v in facts.values()):
        raise Refused(f"{path} must name every one of {', '.join(KEPT)}")
    return facts


def compare(image: str, found: dict[str, str], expected: dict[str, str]) -> None:
    missing = [key for key in KEPT if not found.get(key)]
    if missing:
        raise Refused(f"{image}: the probe could not read {', '.join(missing)}; "
                      "an image whose collation libraries are unknown is not published")
    changed = [f"{key} {found[key]!r} (banks were created on {expected[key]!r})"
               for key in KEPT if found[key] != expected[key]]
    if changed:
        raise Refused(f"{image} changes {', '.join(changed)}: every update would move "
                      "banks onto it without rebuilding their indexes. Keep the image on "
                      "the line in ops/pg-image-identity.json; moving off it is the bank "
                      "migration (issue #2225)")


def probe(image: str, docker: str = "docker") -> dict[str, str]:
    run = subprocess.run(
        [docker, "run", "--rm", "--pull", "never", "--network", "none", "--cap-drop", "ALL",
         "--security-opt", "no-new-privileges:true", "--entrypoint", "sh", image,
         "-c", IMAGE_FACTS],
        capture_output=True, text=True, timeout=300)
    return parse(run.stdout) if run.returncode == 0 else {}


def check(images: list[str], expected: dict[str, str], read=None) -> list[str]:
    lines = []
    for image in images:
        found = (read or probe)(image)
        compare(image, found, expected)
        lines.append(f"{image}: " + ", ".join(f"{k}={found[k]}" for k in (*KEPT, "pg_version")
                                              if k in found))
    return lines


def has_previous(manifests: list[dict], arch: str) -> bool:
    """The release before ARM support has no ARM cluster to compare."""
    platforms = [entry.get("platform") for entry in manifests
                 if entry.get("platform") != {"os": "unknown", "architecture": "unknown"}]
    amd64 = {"os": "linux", "architecture": "amd64"}
    arm64 = {"os": "linux", "architecture": "arm64"}
    if platforms == [amd64]:
        return arch == "amd64"
    if platforms != [amd64, arm64]:
        raise Refused(f"unexpected previous PostgreSQL platforms: {platforms}")
    return True


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=("check", "previous"))
    parser.add_argument("images", nargs="+")
    args = parser.parse_args(argv)
    try:
        if args.command == "previous":
            archive, previous, arch = args.images
            subprocess.run(["skopeo", "copy", f"oci-archive:{archive}", "docker-daemon:checked-pg:18"],
                           stdout=sys.stderr, check=True)
            for line in check(["checked-pg:18"], baseline()):
                print(line, file=sys.stderr)
            raw = subprocess.check_output(["skopeo", "inspect", "--raw", f"docker://{previous}"])
            if has_previous(json.loads(raw)["manifests"], arch):
                print("sha256:" + hashlib.sha256(raw).hexdigest())
            return 0
        for line in check(args.images, baseline()):
            print(line)
    except Refused as refused:
        print(f"refused: {refused}", file=sys.stderr)
        return 1
    print("every image keeps the bank's OS release, C and ICU libraries and PostgreSQL major")
    return 0


if __name__ == "__main__":
    sys.exit(main())
