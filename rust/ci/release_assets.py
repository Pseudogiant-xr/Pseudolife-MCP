"""Package and verify native release assets, with an explicit publication command."""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import zipfile

if __package__:
    from . import release_image, release_version
    from .macos_binary import check_macos_binary
    from .windows_imports import check_windows_imports
else:
    import release_image, release_version
    from macos_binary import check_macos_binary
    from windows_imports import check_windows_imports

ROOT = Path(__file__).resolve().parents[2]
TARGETS = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin", "aarch64-apple-darwin", "x86_64-pc-windows-msvc",
)
COMPOSE_FILES = (
    "docker-compose.yml", "docker-compose.ghcr.yml", "docker-compose.rust-daemon.yml",
    "docker-compose.rust-shadow.yml", "docker-compose.rust-ghcr.yml",
)
BUNDLE_FILES = (*COMPOSE_FILES, "Dockerfile.extractor")
READY_MARKER = "RELEASE-READY.json"


def checked_version(version: str) -> str:
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[a-zA-Z0-9.-]*)", version):
        raise ValueError("expected a release version without a leading v or path separators")
    return version


def version(root: Path = ROOT) -> str:
    """The release version (rust/ci/release_version.py), after checking every
    field the version cut writes equals it."""
    return checked_version(release_version.check(root))


def asset_name(value: str, target: str) -> str:
    checked_version(value)
    if target not in TARGETS:
        raise ValueError("unsupported release target")
    suffix = ".zip" if target.endswith("msvc") else ".tar.gz"
    return f"pseudolife-mcp-{value}-{target}{suffix}"


def tar_member(stream: tarfile.TarFile, name: str, data: bytes, mode: int) -> None:
    member = tarfile.TarInfo(name)
    member.size, member.mode = len(data), mode
    stream.addfile(member, io.BytesIO(data))


@contextmanager
def tar_archive(path: Path):
    # Normalize archive metadata: retries with identical inputs have identical bytes.
    with path.open("wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w") as stream:
            yield stream


def package(binary: Path, value: str, target: str, out: Path) -> Path:
    archive = out / asset_name(value, target)
    if binary.is_symlink() or not binary.is_file() or binary.stat().st_size == 0:
        raise ValueError("expected a nonempty regular native binary")
    out.mkdir(parents=True, exist_ok=True)
    if target.endswith("msvc"):
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as stream:
            member = zipfile.ZipInfo("pseudolife-mcp.exe", date_time=(1980, 1, 1, 0, 0, 0))
            member.compress_type = zipfile.ZIP_DEFLATED
            stream.writestr(member, binary.read_bytes())
    else:
        with tar_archive(archive) as stream:
            tar_member(stream, "pseudolife-mcp", binary.read_bytes(), 0o755)
    return archive


def binary_contents(archive: Path, target: str) -> tuple[str, bytes]:
    if target not in TARGETS:
        raise ValueError("unsupported release target")
    if target.endswith("msvc"):
        name = "pseudolife-mcp.exe"
        with zipfile.ZipFile(archive) as stream:
            if stream.namelist() != [name]:
                raise ValueError("unexpected binary archive members")
            data = stream.read(name)
    else:
        name = "pseudolife-mcp"
        with tarfile.open(archive) as stream:
            members = stream.getmembers()
            if len(members) != 1 or members[0].name != name:
                raise ValueError("unexpected binary archive members")
            if not members[0].isfile() or members[0].mode != 0o755:
                raise ValueError("expected a regular executable with mode 0755")
            data = stream.extractfile(members[0]).read()
    if not data:
        raise ValueError("empty binary archive")
    return name, data


def smoke(archive: Path, value: str, target: str) -> None:
    name, data = binary_contents(archive, target)
    if target == "x86_64-pc-windows-msvc":
        check_windows_imports(data)
    elif target.endswith("apple-darwin"):
        check_macos_binary(data, target)
    with tempfile.TemporaryDirectory(prefix="native-release-") as directory:
        binary = Path(directory) / name
        binary.write_bytes(data)
        binary.chmod(0o755)
        result = subprocess.run([str(binary), "version"], check=True, capture_output=True, text=True, timeout=30)
        if result.stdout.splitlines()[0] != "pseudolife-mcp " + checked_version(value):
            raise ValueError("archive executable reports a different release version")
    print(f"archive executable version verified: {archive.name}")


def assemble(root: Path, value: str, out: Path) -> None:
    expected = {asset_name(value, target) for target in TARGETS}
    if {path.name for path in out.iterdir()} != expected:
        raise ValueError("native asset set must contain exactly one archive for every target")
    for target in TARGETS:
        binary_contents(out / asset_name(value, target), target)
    compose = out / f"pseudolife-compose-{checked_version(value)}.tar.gz"
    with tar_archive(compose) as stream:
        for name in BUNDLE_FILES:
            tar_member(stream, name, (root / "ops" / name).read_bytes(), 0o644)
    names = sorted(expected | {compose.name})
    lines = [hashlib.sha256((out / name).read_bytes()).hexdigest() + "  " + name + "\n" for name in names]
    (out / "SHA256SUMS").write_text("".join(lines), encoding="utf-8", newline="\n")
    print("complete native release asset set: " + ", ".join(names))


def verified_assets(value: str, out: Path) -> dict[str, str]:
    expected = {asset_name(value, target) for target in TARGETS}
    expected.add(f"pseudolife-compose-{checked_version(value)}.tar.gz")
    files = {path.name: path for path in out.iterdir()}
    if set(files) != expected | {"SHA256SUMS"} or any(
        path.is_symlink() or not path.is_file() for path in files.values()
    ):
        raise ValueError("release directory must contain exactly the six archives and SHA256SUMS")
    digests = {}
    for line in files["SHA256SUMS"].read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([A-Za-z0-9_.-]+)", line)
        if not match or match[2] in digests:
            raise ValueError("invalid or duplicate checksum entry")
        digests[match[2]] = match[1]
    if set(digests) != expected:
        raise ValueError("checksum manifest must list exactly the six release archives")
    for name, digest in digests.items():
        if hashlib.sha256(files[name].read_bytes()).hexdigest() != digest:
            raise ValueError(f"local asset checksum differs: {name}")
    digests["SHA256SUMS"] = hashlib.sha256(files["SHA256SUMS"].read_bytes()).hexdigest()
    return digests


def upload_missing(out: Path, tag: str, repo: str, digests: dict[str, str]) -> None:
    release = json.loads(subprocess.check_output(
        ["gh", "release", "view", tag, "--repo", repo, "--json", "assets"]))
    names = [asset["name"] for asset in release["assets"] if asset["name"] in digests]
    present = set(names)
    if len(names) != len(present):
        raise ValueError("release lists duplicate assets to verify")
    # Check every existing asset before uploading any missing one. A retry
    # never replaces published bytes, including the checksum manifest itself.
    with tempfile.TemporaryDirectory(prefix="native-published-") as directory:
        for name in sorted(present):
            subprocess.run(["gh", "release", "download", tag, "--repo", repo,
                            "--pattern", name, "--dir", directory], check=True)
            if hashlib.sha256((Path(directory) / name).read_bytes()).hexdigest() != digests[name]:
                raise ValueError(f"published asset differs: {name}")
    for name in sorted(digests.keys() - present):
        subprocess.run(["gh", "release", "upload", tag, str(out / name), "--repo", repo], check=True)


def publish_assets(value: str, out: Path, tag: str, repo: str) -> None:
    if tag != "v" + checked_version(value):
        raise ValueError("release tag differs from native package version")
    upload_missing(out, tag, repo, verified_assets(value, out))
    print("native release assets verified; only missing assets uploaded")


def publish_ready(value: str, tag: str, repo: str, commit: str, images: dict[str, str]) -> None:
    if tag != "v" + checked_version(value):
        raise ValueError("release tag differs from native package version")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("expected the full release commit SHA")
    # No Python daemon image since 0.26.0: the Python daemon is retired.
    required = {"pseudolife-pg", "pseudolife-daemon-rust"}
    if images.keys() != required or any(
        not re.fullmatch(r"sha256:[0-9a-f]{64}", digest) for digest in images.values()
    ):
        raise ValueError("expected valid published image digests")
    owner = repo.split("/")[0].lower()
    for name, digest in images.items():
        image_tag = f"18-{value}" if name == "pseudolife-pg" else value
        release_image.verify_published(f"ghcr.io/{owner}/{name}:{image_tag}", digest)
    marker = json.dumps({"version": value, "commit": commit, "images": images,
                         "platforms": ["linux/amd64", "linux/arm64"]},
                        sort_keys=True, indent=2).encode("utf-8") + b"\n"
    with tempfile.TemporaryDirectory(prefix="release-ready-") as directory:
        out = Path(directory)
        (out / READY_MARKER).write_bytes(marker)
        upload_missing(out, tag, repo, {READY_MARKER: hashlib.sha256(marker).hexdigest()})
    print("release readiness marker verified")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("version", "package", "smoke", "assemble", "publish", "publish-ready"))
    parser.add_argument("--target", choices=TARGETS)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--out", type=Path, default=Path("release-assets"))
    args = parser.parse_args()
    value = version()
    if os.environ.get("GITHUB_EVENT_NAME") == "release" and os.environ.get("GITHUB_REF_NAME") != "v" + value:
        raise ValueError("release tag differs from native package version")
    if args.command == "version":
        print(value)
    elif args.command == "assemble":
        assemble(ROOT, value, args.out)
    elif args.command == "publish":
        publish_assets(value, args.out, os.environ["GITHUB_REF_NAME"], os.environ["GITHUB_REPOSITORY"])
    elif args.command == "publish-ready":
        images = {
            "pseudolife-pg": os.environ["PG_IMAGE_DIGEST"],
            "pseudolife-daemon-rust": os.environ.get("RUST_IMAGE_DIGEST", ""),
        }
        publish_ready(value, os.environ["GITHUB_REF_NAME"], os.environ["GITHUB_REPOSITORY"],
                      os.environ["GITHUB_SHA"], images)
    else:
        if not args.target or (args.command == "package" and not args.binary):
            parser.error("package needs --binary and --target; smoke needs --target")
        if args.command == "package":
            print(package(args.binary, value, args.target, args.out))
        else:
            smoke(args.out / asset_name(value, args.target), value, args.target)


if __name__ == "__main__":
    main()
