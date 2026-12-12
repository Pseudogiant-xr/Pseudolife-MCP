"""The images we build and the images CI and tests run are pinned.

A floating base tag or an unverified download lets the bytes a user builds
change under the same Dockerfile. The extractor's inputs, the Rust daemon
image's ONNX Runtime, every base image (by tag and digest) and every
third-party image the tracked tree names are checked here; each guard has a
test that feeds it the unpinned form and expects a refusal, and one that
feeds it an equivalent form and expects it accepted.
"""
import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
EXTRACTOR = ROOT / "ops" / "Dockerfile.extractor"
DAEMON_RUST = ROOT / "ops" / "Dockerfile.daemon-rust"

# Each quantified class excludes the character that ends it (`:`, then `@`), so a
# match never backtracks; `/` path segments fall inside the first class.
DIGEST_FROM = re.compile(r"^FROM [^\s@:]+:[^\s@]+@sha256:[0-9a-f]{64}(?: AS \S+)?$")
HF_REVISION_URL = re.compile(r"^https://huggingface\.co/[^/]+/[^/]+/resolve/[0-9a-f]{40}/[^/]+\.gguf$")
SHA256 = re.compile(r"^[0-9a-f]{64}$")


def _logical_lines(text):
    """Dockerfile instructions with line continuations joined."""
    return [" ".join(line.split()) for line in re.sub(r"\\\n", " ", text).splitlines()]


def _arg(text, name):
    match = re.search(rf"^ARG {name}=(\S+)$", text, re.MULTILINE)
    assert match, f"ARG {name} has no default"
    return match.group(1)


def assert_extractor_pinned(text):
    lines = _logical_lines(text)
    froms = [line for line in lines if line.startswith("FROM ")]
    assert froms, "no FROM"
    for line in froms:
        assert DIGEST_FROM.match(line), f"base image not pinned by digest: {line}"
    assert HF_REVISION_URL.match(_arg(text, "MODEL_URL")), "MODEL_URL must name a revision, not a branch"
    assert SHA256.match(_arg(text, "MODEL_SHA256")), "MODEL_SHA256"
    fetch = next(line for line in lines if line.startswith("RUN ") and "$MODEL_URL" in line)
    download, _, check = fetch.partition(" && ")
    assert "-o /tmp/extractor.gguf" in download, "download target"
    assert check.startswith('{ echo "${MODEL_SHA256} /tmp/extractor.gguf" | sha256sum -c - || {'), "sha256sum check"
    # A MODEL_URL override without its hash is refused with the fix named.
    assert "MODEL_SHA256=<its sha256>" in check and check.endswith("exit 1; }; }"), "mismatch message"
    # The documented smaller model is pinned the same way, with its own hash.
    alt_url = re.search(r"--build-arg MODEL_URL=(\S+)", text)
    alt_sha = re.search(r"--build-arg MODEL_SHA256=(\S+)", text)
    assert alt_url and HF_REVISION_URL.match(alt_url.group(1)), "alternative MODEL_URL"
    assert alt_sha and SHA256.match(alt_sha.group(1)), "alternative MODEL_SHA256"


def assert_daemon_rust_ort_pinned(text):
    lines = _logical_lines(text)
    assert not any(line.startswith("FROM python") for line in lines), "Python build stage"
    assert "pip install" not in text, "pip install"
    versions = set()
    for arch, wheel_arch in (("AMD64", "x86_64"), ("ARM64", "aarch64")):
        url = _arg(text, f"ORT_WHEEL_URL_{arch}")
        assert url.startswith("https://files.pythonhosted.org/"), f"ORT wheel source {arch}"
        assert url.endswith(f"_{wheel_arch}.whl"), f"ORT wheel platform {arch}"
        versions.add(re.search(r"/onnxruntime-(\d+\.\d+\.\d+)-", url).group(1))
        assert SHA256.match(_arg(text, f"ORT_WHEEL_SHA256_{arch}")), f"ORT_WHEEL_SHA256_{arch}"
    assert len(versions) == 1, "both wheels name one ONNX Runtime version"
    run = next(line for line in lines if line.startswith("RUN ") and "$ORT_WHEEL_URL_AMD64" in line)
    assert 'amd64) url="$ORT_WHEEL_URL_AMD64" sha="$ORT_WHEEL_SHA256_AMD64" ;;' in run, "amd64 selection"
    assert 'arm64) url="$ORT_WHEEL_URL_ARM64" sha="$ORT_WHEEL_SHA256_ARM64" ;;' in run, "arm64 selection"
    assert re.search(r'\*\) echo "ONNX Runtime: no pinned wheel for [^"]*" >&2; exit 1 ;;', run), "other platforms refused"
    steps = run.split(" && ")
    check = 'echo "${sha} /tmp/onnxruntime.whl" | sha256sum -c -'
    assert check in steps, "sha256sum check"
    unzip = next(i for i, step in enumerate(steps) if step.startswith("unzip "))
    assert steps.index(check) < unzip, "check before unpack"
    (version,) = versions
    assert f"ORT_DYLIB_PATH=/opt/ort/libonnxruntime.so.{version}" in text, "ORT_DYLIB_PATH version"


# Debian releases a stage may name, oldest first. Anything else (a floating
# alias such as `stable`, a release this list does not know yet) is refused
# until it is added here.
DEBIAN_RELEASES = ("bookworm", "trixie", "forky")
_RELEASE = "|".join(DEBIAN_RELEASES)
_DIGEST = r"@sha256:[0-9a-f]{64}"
DEBIAN_BASE = re.compile(
    rf"^(?:docker\.io/(?:library/)?)?(?:rust:[0-9.]+-(?P<rust>{_RELEASE})|debian:(?P<debian>{_RELEASE})-slim){_DIGEST}$")
PGDG_SOURCE = re.compile(rf"https://apt\.postgresql\.org/pub/repos/apt/?\s+(?P<suite>{_RELEASE})-pgdg\s+main\b")


def _instructions(text):
    """(keyword, arguments) per Dockerfile instruction: comment lines are
    dropped first (Docker drops them inside continuations too), then
    continuations are joined; keywords are case-insensitive."""
    kept = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
    steps = []
    for line in re.sub(r"\\\n", " ", kept).splitlines():
        if line.strip():
            keyword, _, rest = line.strip().partition(" ")
            steps.append((keyword.upper(), " ".join(rest.split())))
    return steps


def assert_daemon_rust_one_debian_suite(text):
    """Every stage, the PostgreSQL apt source and the cargo target cache name
    one Debian release.

    A builder newer than the runtime links against a glibc the runtime lacks;
    a PGDG suite other than the runtime's installs libraries built for
    another release; cargo does not track glibc, so a target cache shared
    across releases returns objects linked against another one. Every base,
    PostgreSQL source and target cache mount must be one this check reads:
    any other is refused, not skipped.
    """
    steps = _instructions(text)
    releases = set()
    froms = [rest for keyword, rest in steps if keyword == "FROM"]
    assert froms, "no FROM"
    for rest in froms:
        words = rest.split()
        while words and words[0].startswith("--"):
            assert words[0].startswith("--platform="), f"FROM flag this check does not read: {rest}"
            words.pop(0)
        assert len(words) in (1, 3) and (len(words) == 1 or words[1].upper() == "AS"), f"FROM this check does not read: {rest}"
        match = DEBIAN_BASE.match(words[0])
        assert match, f"base image names no Debian release this check reads: {rest}"
        releases.add(match.group("rust") or match.group("debian"))
    runs = " ".join(rest for keyword, rest in steps if keyword == "RUN")
    assert "suites:" not in runs.lower(), "a deb822 apt source this check does not read"
    mentions = len(re.findall(r"apt\.postgresql\.org", runs, re.IGNORECASE))
    sources = [m.group("suite") for m in PGDG_SOURCE.finditer(runs)]
    assert sources, "no PostgreSQL apt source"
    assert len(sources) == mentions, "a PostgreSQL apt source this check does not read"
    releases.update(sources)
    targets = 0
    for mount in re.findall(r"--mount=(\S+)", runs):
        options = dict(option.partition("=")[::2] for option in mount.split(","))
        if options.get("target", options.get("dst", options.get("destination"))) == "/build/rust/target":
            targets += 1
            cache = options.get("id", "")
            assert re.fullmatch(rf"w3j-cargo-target-(?:{_RELEASE})", cache), f"target cache not named for a release: {cache!r}"
            releases.add(cache.removeprefix("w3j-cargo-target-"))
    assert targets, "no cargo target cache mount this check reads"
    assert len(releases) == 1, f"stages and apt sources name several Debian releases: {sorted(releases)}"


def _current_release(text):
    return re.search(rf"FROM debian:({_RELEASE})-slim{_DIGEST}\n", text).group(1)


def _other_release(text):
    return next(r for r in DEBIAN_RELEASES if r != _current_release(text))


def test_daemon_rust_stages_share_one_debian_release():
    assert_daemon_rust_one_debian_suite(DAEMON_RUST.read_text(encoding="utf-8"))


# Each takes the real file and the release it does not use. Every result
# must differ from the input and be refused.
SUITE_MUTATIONS = {
    "builder-other": (rf"FROM rust:([0-9.]+)-\w+({_DIGEST}) AS builder", r"FROM rust:\1-{other}\2 AS builder"),
    "builder-lowercase-other": (rf"FROM rust:([0-9.]+)-\w+({_DIGEST}) AS builder", r"from rust:\1-{other}\2 AS builder"),
    "runtime-other": (rf"FROM debian:\w+-slim({_DIGEST})\n", r"FROM debian:{other}-slim\1\n"),
    "inputs-other": (rf"FROM debian:\w+-slim({_DIGEST}) AS runtime-inputs", r"FROM debian:{other}-slim\1 AS runtime-inputs"),
    # Each base names its digest: a tag alone can move under the same text.
    "builder-unpinned": (rf"FROM rust:([0-9.]+-\w+){_DIGEST} AS builder", r"FROM rust:\1 AS builder"),
    "inputs-unpinned": (rf"FROM debian:(\w+-slim){_DIGEST} AS runtime-inputs", r"FROM debian:\1 AS runtime-inputs"),
    "runtime-unpinned": (rf"FROM debian:(\w+-slim){_DIGEST}\n", r"FROM debian:\1\n"),
    "runtime-short-digest": (r"(FROM debian:\w+-slim@sha256:)[0-9a-f]{64}\n", r"\g<1>8aa5a7bf5a19\n"),
    "runtime-digest-without-tag": (rf"FROM debian:\w+-slim({_DIGEST})\n", r"FROM debian\1\n"),
    "runtime-pgdg-other": (r"(/usr/share/keyrings/pgdg\.gpg\] https://apt\.postgresql\.org/pub/repos/apt )\w+-pgdg",
                           r"\1{other}-pgdg"),
    "inputs-pgdg-other": (r"(/opt/pgdg/pgdg\.gpg\] https://apt\.postgresql\.org/pub/repos/apt )\w+-pgdg",
                          r"\1{other}-pgdg"),
    "pgdg-other-with-slash": (r"(/opt/pgdg/pgdg\.gpg\] https://apt\.postgresql\.org/pub/repos/apt) \w+-pgdg",
                              r"\1/ {other}-pgdg"),
    "pgdg-over-http": (r"(/opt/pgdg/pgdg\.gpg\] )https://apt\.postgresql\.org", r"\1http://apt.postgresql.org"),
    "pgdg-not-a-suite": (r"(/opt/pgdg/pgdg\.gpg\] https://apt\.postgresql\.org/pub/repos/apt )(\w+)-pgdg", r"\1\2"),
    "pgdg-deb822": (r"echo \"deb \[signed-by=/opt/pgdg/pgdg\.gpg\] https://apt\.postgresql\.org/pub/repos/apt \w+-pgdg main\"",
                    r"printf 'Types: deb\\nURIs: https://apt.postgresql.org/pub/repos/apt\\nSuites: {other}-pgdg\\n'"),
    "shared-target-cache": (r"id=w3j-cargo-target-\w+,", "id=w3j-cargo-target,"),
    "other-target-cache": (r"id=w3j-cargo-target-\w+,", "id=w3j-cargo-target-{other},"),
    "floating-base": (rf"FROM debian:\w+-slim({_DIGEST})\n", r"FROM debian:stable-slim\1\n"),
    "unknown-from-flag": (rf"FROM debian:(\w+-slim{_DIGEST})\n", r"FROM --squash debian:\1\n"),
}


@pytest.mark.parametrize("mutation", SUITE_MUTATIONS)
def test_one_debian_release_guard_rejects_mixed_releases(mutation):
    pattern, replacement = SUITE_MUTATIONS[mutation]
    text = DAEMON_RUST.read_text(encoding="utf-8")
    mutated, count = re.subn(pattern, replacement.replace("{other}", _other_release(text)), text, count=1)
    assert count == 1 and mutated != text, mutation
    with pytest.raises(AssertionError):
        assert_daemon_rust_one_debian_suite(mutated)


# Forms Docker reads the same way: the guard must accept each one.
SUITE_NEAR_MISSES = {
    "lowercase-from": (rf"FROM debian:(\w+-slim{_DIGEST})\n", r"from debian:\1\n"),
    "registry-prefixed-base": (rf"FROM debian:(\w+-slim{_DIGEST})\n", r"FROM docker.io/library/debian:\1\n"),
    "platform-flag": (rf"FROM rust:([0-9.]+-\w+{_DIGEST}) AS builder", r"FROM --platform=$BUILDPLATFORM rust:\1 AS builder"),
    "mount-options-reordered": (r"--mount=type=cache,id=(w3j-cargo-target-\w+),target=/build/rust/target,sharing=locked",
                                r"--mount=type=cache,target=/build/rust/target,sharing=locked,id=\1"),
    "apt-whitespace": (r"(/opt/pgdg/pgdg\.gpg\] https://apt\.postgresql\.org/pub/repos/apt) (\w+-pgdg) main",
                       r"\1  \2  main"),
    "comment-quotes-another-release": (rf"(FROM debian:\w+-slim{_DIGEST}\n)",
                                       "# was: deb https://apt.postgresql.org/pub/repos/apt {other}-pgdg main\n\\1"),
}


@pytest.mark.parametrize("form", SUITE_NEAR_MISSES)
def test_one_debian_release_guard_accepts_equivalent_forms(form):
    pattern, replacement = SUITE_NEAR_MISSES[form]
    text = DAEMON_RUST.read_text(encoding="utf-8")
    changed, count = re.subn(pattern, replacement.replace("{other}", _other_release(text)), text, count=1)
    assert count == 1 and changed != text, form
    assert_daemon_rust_one_debian_suite(changed)


PG_BASE = re.compile(rf"^FROM (?P<image>pgvector/pgvector:(\d+\.\d+\.\d+)-pg(\d+)-(?:{_RELEASE})){_DIGEST}$",
                     re.MULTILINE)


def _postgres_base():
    text = (ROOT / "ops" / "Dockerfile.pg").read_text(encoding="utf-8")
    froms = [rest for keyword, rest in _instructions(text) if keyword == "FROM"]
    assert len(froms) == 1, froms
    return PG_BASE.match("FROM " + froms[0])


def test_postgres_image_names_its_debian_and_pgvector_releases():
    # The unversioned tags follow upstream's default Debian release and its
    # newest pgvector. A bank's text indexes are sorted by the glibc it was
    # created under, so the release may change only as a planned collation
    # migration (#2225), and a pgvector release moves the harness goldens.
    # The digest keeps the base from moving under the same tag.
    assert _postgres_base(), "ops/Dockerfile.pg must name pgvector, PostgreSQL major, Debian release and digest"


@pytest.mark.parametrize("base", [
    "pgvector/pgvector:pg18", "pgvector/pgvector:pg18-bookworm", "pgvector/pgvector:0.8.7-pg18",
    "pgvector/pgvector:0.8.7-pg18-stable", "pgvector/pgvector:0.8-pg18-bookworm", "postgres:18-bookworm",
    "pgvector/pgvector:0.8.7-pg18-bookworm", "pgvector/pgvector:0.8.7-pg18-bookworm@sha256:38681dc6eaf5",
    "pgvector/pgvector@sha256:" + "a" * 64,
])
def test_postgres_release_guard_rejects_a_floating_or_foreign_base(base):
    assert not PG_BASE.match(f"FROM {base}")


# Every reference in the tracked tree to an image from these third-party
# repositories names its tag and its digest, and one repository:tag names one
# digest everywhere: CI services, compose files, Dockerfiles, and the test and
# harness code hosted jobs run (`docker run`, `docker pull` inside a test),
# which rust/ci/workflow_pins.py cannot see into. An image a tag names can
# change under the same text; a digest cannot. This list is the repositories
# the tree names today: an image from a repository not listed here, one on a
# registry other than Docker Hub's spellings below, a single-name image
# (rust, debian, python) whose tag starts with none of SINGLE_NAME_TAGS, or a
# reference built from pieces at run time, is outside this scan.
THIRD_PARTY_REPOSITORIES = ("rust", "debian", "python", "pgvector/pgvector", "moby/buildkit", "curlimages/curl",
                            "ghcr.io/ggml-org/llama.cpp")
_REPOSITORY = "|".join(re.escape(name) for name in THIRD_PARTY_REPOSITORIES)
# Docker Hub under each name it answers to, and Google's mirror of it.
HUB_PREFIX = r"(?:(?:docker\.io|index\.docker\.io|registry-1\.docker\.io|mirror\.gcr\.io)/)?(?:library/)?"
# A reference starts where no name, path or variable character precedes it
# (`w3j-daemon-rust:prep` and `github.com/pgvector/pgvector` are not images),
# may carry a Docker Hub prefix, and ends where no path segment follows.
IMAGE_REF = re.compile(
    r"(?<![\w.\-/@:$])" + HUB_PREFIX + r"(?:" + _REPOSITORY + r")(?![\w/.-])"
    r"(?::[^\s\"'`()\[\],@\\;]*)?(?:@sha256:[0-9a-f]{64})?")
PINNED_REF = re.compile(r"(?P<image>(?P<repository>[^\s:@]+):(?P<tag>[A-Za-z0-9_][A-Za-z0-9_.-]*))"
                        r"@sha256:(?P<digest>[0-9a-f]{64})")
# The tags a single-name image's tag starts with (a version, or a release or
# variant word): `python:pip` or `python:pytest` in a profile is a key, not
# an image.
SINGLE_NAME_TAGS = re.compile(r"(?i)(?:\d|latest|slim|alpine|bookworm|trixie|bullseye|buster|sid|stable|testing|"
                              r"unstable|nightly|rc|beta|windowsservercore|nanoserver)")
# Records are kept two ways. Docs and data (DATA_SUFFIXES) run nothing, and
# their lines move whenever anyone edits above them (CHANGELOG.md at every
# release fold), so IMAGE_RECORDS keys them by (file, reference) -> how many
# times that file names it. Any other file may run what it names, so
# LINE_RECORDS keys it by exact file, line and reference: one more, or one
# moved, is checked like any other reference.
DATA_SUFFIXES = frozenset({".md", ".json", ".jsonl", ".txt", ".csv", ".rst"})
IMAGE_RECORDS = {
    ("CHANGELOG.md", "curlimages/curl:8.23.0"): 1,
    ("CHANGELOG.md", "ghcr.io/ggml-org/llama.cpp:server-b12767"): 1,
    ("CHANGELOG.md", "pgvector/pgvector:pg18"): 1,
    ("CHANGELOG.md", "python:3.12-slim"): 1,
    ("docs/atlas/atlas.json", "debian:trixie-slim"): 1,
    ("docs/atlas/atlas.json", "pgvector/pgvector:0.8.7-pg18-bookworm"): 1,
    ("docs/specs/2026-06-10-v0.2-phase1-daemon-postgres-plan.md", "pgvector/pgvector:pg16"): 1,
    ("docs/specs/2026-06-18-pluggable-llm-extraction-plan.md", "ghcr.io/ggml-org/llama.cpp:server"): 1,
    ("docs/specs/2026-06-22-graph-foundation-plan.md", "pgvector/pgvector:pg16"): 1,
    ("docs/superpowers/plans/2026-07-10-armbprime-slot-consistency.md", "ghcr.io/ggml-org/llama.cpp:server-cuda"): 1,
    ("evals/data/judge_eval_20260816.json", "pgvector/pgvector:pg16"): 3,
    ("evals/results/beam-100K-qwen-27b-chip12-b16.jsonl", "python:3.11-slim"): 34,
    ("evals/results/beam-100K-qwen-27b-chip5-b16.jsonl", "python:3.11-slim"): 28,
    ("evals/results/beam-100K-qwen-27b-digest-b16.jsonl", "python:3.11-slim"): 42,
    ("evals/results/beam-100K-qwen-27b-p1-b16.jsonl", "python:3.11-slim"): 28,
    ("evals/results/beam-100K-qwen-27b-raglite-smoke.jsonl", "python:3.11-slim"): 10,
    ("evals/results/beam-100K-qwen-27b-refind-smoke.jsonl", "python:3.11-slim"): 9,
    ("evals/results/beam-readersweep-opus-sweep.jsonl", "python:3.11-slim"): 4,
    ("evals/results/beam-readersweep-opus-sweep.serve.jsonl", "python:3.11-slim"): 18,
    ("evals/results/g2-installed-proofs-20261107/summary.json", "debian:bookworm"): 1,
    ("evals/results/judge-ladder-20260816.json", "pgvector/pgvector:pg16"): 5,
    ("evals/results/judge-ladder-caution-20260831.json", "pgvector/pgvector:pg16"): 2,
    ("evals/results/judge-ladder-effort-20260831.json", "pgvector/pgvector:pg16"): 3,
    ("evals/results/judge-ladder-qwen38-20260817.json", "pgvector/pgvector:pg16"): 1,
    ("evals/results/judge-ladder-qwen38-thinking-20260817.json", "pgvector/pgvector:pg16"): 1,
    ("evals/results/judge-ladder-qwen38-thinklow-20260817.json", "pgvector/pgvector:pg16"): 1,
    ("evals/results/judge-ladder-qwen38-thinklow-smoke-20260817.json", "pgvector/pgvector:pg16"): 1,
    ("evals/results/judge-ladder-qwen38-xhigh-20260817.json", "pgvector/pgvector:pg16"): 1,
    ("rust/CUTOVER.md", "debian:trixie-slim"): 1,
    ("rust/daemon/divergences/startup-and-configuration/shipped-python-3-12-unicode-15-against.md",
     "python:3.12-slim"): 1,
    ("rust/daemon/harness/goldens/w2e-slots.json", "pgvector/pgvector:pg16"): 2,
    ("rust/daemon/spec.md", "python:3.12-slim"): 1,
    ("rust/parity/maintainer-sent-native-candidate/_section.md", "python:3.12-slim"): 1,
}
LINE_RECORDS = {
    # The 7 November 2026 installed-proof harness, kept with its results; no job runs it.
    ("evals/results/g2-installed-proofs-20261107/harness/Dockerfile.host", 4, "debian:bookworm"),
    ("evals/results/g2-installed-proofs-20261107/harness/extract_summary.py", 95, "debian:bookworm"),
    # A comment naming the form of ops/Dockerfile.pg's base.
    ("ops/Dockerfile.daemon-rust", 13, "pgvector/pgvector:<pgvector>-pgNN-<release>"),
    # A pattern that reads ops/Dockerfile.pg's base, not an image.
    ("rust/daemon/test_container.py", 177, "pgvector/pgvector:"),
}
# These files hold refusal and acceptance cases for the image guards as data
# and run no image.
IMAGE_GUARDS = ("tests/test_image_supply_chain_pins.py", "tests/test_workflow_pins.py")


def _clean(ref):
    """A reference as written, without the sentence punctuation that may end it."""
    return ref.rstrip(".")


def _repository_ref(ref):
    """A reference without the Docker Hub prefix it may carry."""
    return re.sub(r"^" + HUB_PREFIX, "", ref)


def _names_an_image(ref):
    """Whether a scan hit is an image reference: a bare word (rust, debian,
    python) or a `python:` key is not, nor is a single-name repository with
    a tag no image of it carries (`python:pip`)."""
    name, _, tag = _repository_ref(ref).partition(":")
    if "/" not in ref and "@" not in ref and not tag:
        return False
    return "/" in name or not tag or bool(SINGLE_NAME_TAGS.match(tag))


def images_out_of_line(hits, whole_tree=False):
    """What the tree scan refuses: (path, reference, why) for each hit
    (path, line, reference) that is not `repository:tag@sha256:<digest>`,
    each repository:tag that names more than one digest, and (for the whole
    tree's hits) each record the tree no longer matches."""
    wrong, digests, counts, lines = [], {}, {}, set()
    for path, line, ref in hits:
        if path in IMAGE_GUARDS:
            continue
        if Path(path).suffix in DATA_SUFFIXES and (path, ref) in IMAGE_RECORDS:
            counts[(path, ref)] = counts.get((path, ref), 0) + 1
            continue
        if (path, line, ref) in LINE_RECORDS:
            lines.add((path, line, ref))
            continue
        match = PINNED_REF.fullmatch(_repository_ref(ref))
        if not match:
            wrong.append((f"{path}:{line}", ref, "names no tag and digest"))
            continue
        digests.setdefault(match["image"], {}).setdefault(match["digest"], []).append(path)
    for image, seen in sorted(digests.items()):
        if len(seen) > 1:
            wrong.append((", ".join(sorted({p for paths in seen.values() for p in paths})), image,
                          f"names {len(seen)} digests: {sorted(seen)}"))
    for key, expected in sorted(IMAGE_RECORDS.items()):
        if (whole_tree or key in counts) and counts.get(key, 0) != expected:
            wrong.append((key[0], key[1], f"IMAGE_RECORDS expects {expected}, the tree has {counts.get(key, 0)}"))
    if whole_tree:
        for path, line, ref in sorted(LINE_RECORDS - lines):
            wrong.append((f"{path}:{line}", ref, "LINE_RECORDS expects it at that line, and the tree has none there"))
    return wrong


def _tree_image_refs():
    import subprocess

    out = subprocess.run(["git", "grep", "-I", "-n", "-o", "-P", IMAGE_REF.pattern],
                         cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    assert out.returncode in (0, 1), out.stderr
    hits = []
    for line in out.stdout.splitlines():
        path, lineno, ref = line.split(":", 2)
        ref = _clean(ref)
        if _names_an_image(ref):
            hits.append((path, int(lineno), ref))
    return hits


def test_every_third_party_image_in_the_tree_names_its_digest():
    wrong = images_out_of_line(_tree_image_refs(), whole_tree=True)
    assert not wrong, (
        "these image references can change under the same text; name the tag and its digest "
        "(`python rust/ci/workflow_pins.py write --image <repository>:<tag>` writes them), one digest per "
        "repository:tag, or add a dated record to IMAGE_RECORDS (docs and data) or LINE_RECORDS:\n"
        + "\n".join(f"{path}: {ref}: {why}" for path, ref, why in wrong))


def test_records_of_files_that_may_run_what_they_name_are_kept_by_line():
    assert not [key for key in IMAGE_RECORDS if Path(key[0]).suffix not in DATA_SUFFIXES]


def test_every_pgvector_image_in_the_tree_is_the_shipped_base():
    base = _postgres_base()
    assert base, "ops/Dockerfile.pg's base is not pinned"
    shipped = base.group(0).removeprefix("FROM ")
    pgvector = [(path, _repository_ref(ref)) for path, line, ref in _tree_image_refs()
                if _repository_ref(ref).startswith("pgvector/pgvector")
                and path not in IMAGE_GUARDS and (path, ref) not in IMAGE_RECORDS
                and (path, line, ref) not in LINE_RECORDS]
    assert ("ops/Dockerfile.pg", shipped) in pgvector, "the scan did not find ops/Dockerfile.pg's base"
    wrong = [(path, ref) for path, ref in pgvector if ref != shipped]
    assert not wrong, (
        f"these pgvector/pgvector references are not ops/Dockerfile.pg's base {shipped}; "
        f"name that image (CI and tests run the PostgreSQL we ship): {wrong}")


PINNED_EXAMPLE = "pgvector/pgvector:0.8.7-pg18-bookworm@sha256:" + "a" * 64


@pytest.mark.parametrize("ref", [
    "pgvector/pgvector", "pgvector/pgvector:latest", "pgvector/pgvector:0.8.7-pg18-bookworm",
    "docker.io/pgvector/pgvector:pg18", "debian:trixie-slim", "docker.io/library/debian:trixie-slim",
    "python:3.12-slim-bookworm", "rust:1.94-trixie", "moby/buildkit:buildx-stable-1",
    "pgvector/pgvector@sha256:" + "a" * 64,
    "library/debian:trixie-slim", "index.docker.io/library/python:3.12", "registry-1.docker.io/library/rust:1.94",
    "mirror.gcr.io/library/debian:trixie-slim", "mirror.gcr.io/pgvector/pgvector:pg18", "python:latest",
    "debian:bookworm",
])
def test_image_scan_refuses_a_reference_without_tag_and_digest(ref):
    found = [_clean(m.group(0)) for m in IMAGE_REF.finditer(f"    image: {ref}\n")]
    assert found == [ref]
    assert all(_names_an_image(r) for r in found)
    assert images_out_of_line([("x.py", 1, r) for r in found])


def test_image_scan_refuses_two_digests_for_one_tag():
    other = PINNED_EXAMPLE.replace("a" * 64, "b" * 64)
    assert images_out_of_line([("a.yml", 1, PINNED_EXAMPLE), ("b.py", 1, PINNED_EXAMPLE)]) == []
    assert images_out_of_line([("a.yml", 1, PINNED_EXAMPLE), ("b.py", 1, other)])
    # A Docker Hub prefix, under any of its spellings, names the same image.
    for prefix in ("docker.io/", "index.docker.io/", "mirror.gcr.io/"):
        assert images_out_of_line([("a.yml", 1, PINNED_EXAMPLE), ("b.py", 1, prefix + other)])
        assert images_out_of_line([("a.yml", 1, PINNED_EXAMPLE), ("b.py", 1, prefix + PINNED_EXAMPLE)]) == []


def test_image_scan_refuses_a_stale_record():
    record = next(iter(IMAGE_RECORDS))
    assert images_out_of_line([], whole_tree=True)  # every record expects at least one hit
    assert images_out_of_line([(record[0], 1, record[1])] * (IMAGE_RECORDS[record] + 1))
    assert not images_out_of_line([(record[0], line, record[1]) for line in range(IMAGE_RECORDS[record])])


def test_a_line_record_covers_only_its_own_line():
    path, line, ref = sorted(LINE_RECORDS)[0]
    assert not images_out_of_line([(path, line, ref)])
    assert images_out_of_line([(path, line + 1, ref)])  # moved, or one more
    others = [hit for hit in LINE_RECORDS if hit != (path, line, ref)]
    data = [(p, 1, r) for (p, r), count in IMAGE_RECORDS.items() for _ in range(count)]
    assert [why for _, _, why in images_out_of_line(others + data, whole_tree=True)] == [
        "LINE_RECORDS expects it at that line, and the tree has none there"]


@pytest.mark.parametrize("text, refs", [
    (f"image: {PINNED_EXAMPLE}\n", [PINNED_EXAMPLE]),
    (f'"--postgres-image", "{PINNED_EXAMPLE}"', [PINNED_EXAMPLE]),
    (f'"debian:trixie-slim@sha256:{"c" * 64} python:3.12-slim-bookworm@sha256:{"d" * 64}"',
     [f"debian:trixie-slim@sha256:{'c' * 64}", f"python:3.12-slim-bookworm@sha256:{'d' * 64}"]),
    ("https://github.com/pgvector/pgvector/archive/refs/tags/v0.8.7.tar.gz", []),
    ("see github.com/pgvector/pgvector.", []),
    ("w3j-daemon-rust:prep pseudolife-daemon-rust:checkout ghcr.io/pseudogiant-xr/pseudolife-pg:18", []),
    ("$RUST_IMAGE:tag ${debian}:x", []),
    ('{"python:pip": 3, "python:pytest": 1, "python:pseudolife_memory.cli": 2, "rust:analyzer": 0}', []),
    ("example/stand-in:1 example/python:3.12", []),
])
def test_image_scan_reads_pinned_references_and_ignores_other_names(text, refs):
    found = [_clean(m.group(0)) for m in IMAGE_REF.finditer(text)]
    found = [ref for ref in found if _names_an_image(ref)]
    assert found == refs
    assert not images_out_of_line([("x", 1, r) for r in found])


def test_extractor_image_inputs_are_pinned():
    assert_extractor_pinned(EXTRACTOR.read_text(encoding="utf-8"))


def test_daemon_rust_onnx_runtime_is_hash_checked_without_python():
    assert_daemon_rust_ort_pinned(DAEMON_RUST.read_text(encoding="utf-8"))


def test_daemon_rust_drops_python_era_variables():
    # Nothing in the Rust daemon or the native client reads these; the
    # offline ones misled, since the model provisioner downloads over HTTPS.
    text = DAEMON_RUST.read_text(encoding="utf-8")
    for name in ("CUDA_VISIBLE_DEVICES", "HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE"):
        assert name not in text, name


EXTRACTOR_MUTATIONS = {
    "floating-curl": (r"curlimages/curl:\S+", "curlimages/curl:latest AS fetch"),
    "floating-server": (r"ghcr\.io/ggml-org/llama\.cpp:\S+", "ghcr.io/ggml-org/llama.cpp:server"),
    "branch-model": (r"/resolve/[0-9a-f]{40}/pseudolife", "/resolve/main/pseudolife"),
    "no-check": (r" \\\n    && \{ echo \"\$\{MODEL_SHA256\}[^\n]*\n[^\n]*", ""),
    "silent-mismatch": (r" \\\n         \|\| \{ echo [^\n]*", "; }"),
    "short-hash": (r"ARG MODEL_SHA256=[0-9a-f]{64}", "ARG MODEL_SHA256=3d5930dd"),
    "branch-alternative": (r"/resolve/[0-9a-f]{40}/gemma", "/resolve/main/gemma"),
}


@pytest.mark.parametrize("mutation", EXTRACTOR_MUTATIONS)
def test_extractor_pin_guard_rejects_unpinned_inputs(mutation):
    pattern, replacement = EXTRACTOR_MUTATIONS[mutation]
    text = EXTRACTOR.read_text(encoding="utf-8")
    mutated, count = re.subn(pattern, replacement, text, count=1)
    assert count == 1, mutation
    with pytest.raises(AssertionError):
        assert_extractor_pinned(mutated)


DAEMON_MUTATIONS = {
    "pip-stage": (
        r"FROM debian:\w+-slim@sha256:[0-9a-f]{64} AS runtime-inputs",
        "FROM python:3.12-slim-bookworm AS runtime-inputs\nRUN pip install onnxruntime==1.27.0",
    ),
    "no-check": (r"\n    && echo \"\$\{sha\}[^\n]*", ""),
    "short-hash": (r"ARG ORT_WHEEL_SHA256_AMD64=[0-9a-f]{64}", "ARG ORT_WHEEL_SHA256_AMD64=7c65a743"),
    "arm64-gets-x86-wheel": (r"_aarch64\.manylinux_2_28_aarch64\.whl", "_x86_64.manylinux_2_28_x86_64.whl"),
    "other-arch-accepted": (r"exit 1 ;; \\", r";; \\"),
    "version-drift": (r"ORT_DYLIB_PATH=/opt/ort/libonnxruntime\.so\.\S+", "ORT_DYLIB_PATH=/opt/ort/libonnxruntime.so.1.26.0"),
}


@pytest.mark.parametrize("mutation", DAEMON_MUTATIONS)
def test_daemon_rust_pin_guard_rejects_unverified_runtime(mutation):
    pattern, replacement = DAEMON_MUTATIONS[mutation]
    text = DAEMON_RUST.read_text(encoding="utf-8")
    mutated, count = re.subn(pattern, replacement, text, count=1)
    assert count == 1, mutation
    with pytest.raises(AssertionError):
        assert_daemon_rust_ort_pinned(mutated)
