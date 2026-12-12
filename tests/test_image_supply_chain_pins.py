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
# the shipped Dockerfiles, CI and hosted tests pull; an image from a
# repository not listed here (a hand-run probe's, or a test's synthetic
# workflow data), one on a registry other than Docker Hub's spellings below,
# or a reference built from pieces at run time, is outside this scan.
THIRD_PARTY_REPOSITORIES = ("rust", "debian", "python", "pgvector/pgvector", "moby/buildkit", "curlimages/curl",
                            "ghcr.io/ggml-org/llama.cpp")
_REPOSITORY = "|".join(re.escape(name) for name in THIRD_PARTY_REPOSITORIES)
# Docker Hub under each name it answers to, and Google's mirror of it.
HUB_PREFIX = r"(?:(?:docker\.io|index\.docker\.io|registry-1\.docker\.io|mirror\.gcr\.io)/)?(?:library/)?"
# A reference starts where no name, path or variable character precedes it
# (`w3j-daemon-rust:prep` and `github.com/pgvector/pgvector` are not images),
# or right after a `docker://` or `docker-image://` transport, may carry a
# Docker Hub prefix, and ends where no path segment follows.
IMAGE_REF = re.compile(
    r"(?:(?<![\w.\-/@:$])|(?<=docker://)|(?<=docker-image://))" + HUB_PREFIX + r"(?:" + _REPOSITORY + r")(?![\w/.-])"
    r"(?::[^\s\"'`()\[\],@\\;]*)?(?:@sha256:[0-9a-f]{64})?")
PINNED_REF = re.compile(r"(?P<image>(?P<repository>[^\s:@]+):(?P<tag>[A-Za-z0-9_][A-Za-z0-9_.-]*))"
                        r"@sha256:(?P<digest>[0-9a-f]{64})")
# Every `<repository>:<tag>` of those repositories is read as an image. These
# exact names are not images: the suite profiler's process labels
# (`python:<module>`). They are passed only in docs and data (DATA_SUFFIXES);
# in any other file they are refused like any reference. A new profiler label
# fails once: add its exact name here.
NOT_IMAGES = frozenset({"python:pip", "python:pytest", "python:pseudolife_memory.cli"})
# Records are kept two ways. Docs and data (DATA_SUFFIXES) run nothing, and
# their lines move whenever anyone edits above them (CHANGELOG.md at every
# release fold), so IMAGE_RECORDS keys them by (file, reference) -> how many
# times that file names it. Any other file may run what it names, so
# LINE_RECORDS keys it by (file, reference) -> the exact text (stripped) of
# each line allowed to hold it: a line with other text that holds it (a
# mocked name swapped for a real pull) is checked like any reference, while
# an edit elsewhere in the file changes nothing.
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
    ("evals/results/g2-installed-proofs-20261107/harness/Dockerfile.host", "debian:bookworm"): (
        "FROM debian:bookworm",),
    ("evals/results/g2-installed-proofs-20261107/harness/extract_summary.py", "debian:bookworm"): (
        '"(debian:bookworm, docker-ce 29.9.3, nested cgroup v2), removed after each run; its own "',),
    # A comment naming the form of ops/Dockerfile.pg's base.
    ("ops/Dockerfile.daemon-rust", "pgvector/pgvector:<pgvector>-pgNN-<release>"): (
        "# The bank server's PostgreSQL major (ops/Dockerfile.pg's pgvector/pgvector:<pgvector>-pgNN-<release>).",),
    # A pattern that reads ops/Dockerfile.pg's base, not an image.
    ("rust/daemon/test_container.py", "pgvector/pgvector:"): (
        'server_major = re.search(r"(?m)^FROM pgvector/pgvector:[0-9.]+-pg(\\d+)-[a-z]+@sha256:[0-9a-f]{64}\\s*$", '
        'server).group(1)',),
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
    """Whether a scan hit is a reference: a bare word (rust, debian, python)
    or a `python:` key is not."""
    return "/" in ref or "@" in ref or bool(_repository_ref(ref).partition(":")[2])


def images_out_of_line(hits, whole_tree=False):
    """What the tree scan refuses: (path, reference, why) for each hit
    (path, the stripped text of its line, reference) that is not
    `repository:tag@sha256:<digest>`, each repository:tag that names more
    than one digest, and (for the whole tree's hits) each record the tree no
    longer matches."""
    wrong, digests, counts, lines = [], {}, {}, {}
    for path, text, ref in hits:
        if path in IMAGE_GUARDS:
            continue
        data = Path(path).suffix in DATA_SUFFIXES
        if data and ref in NOT_IMAGES:
            continue
        if data and (path, ref) in IMAGE_RECORDS:
            counts[(path, ref)] = counts.get((path, ref), 0) + 1
            continue
        # A recorded line is allowed as many times as the record lists it; a
        # copy beyond that is checked like any reference.
        allowed = LINE_RECORDS.get((path, ref), ()).count(text)
        if lines.get((path, ref, text), 0) < allowed:
            lines[(path, ref, text)] = lines.get((path, ref, text), 0) + 1
            continue
        match = PINNED_REF.fullmatch(_repository_ref(ref))
        if not match:
            why = "names no tag and digest"
            if ref in NOT_IMAGES or re.fullmatch(r"python:[a-z_][a-z0-9_.]*", ref):
                why += " (a suite profiler label in a data file goes in NOT_IMAGES, by its exact name)"
            wrong.append((path, ref, f"{why}, on the line `{text[:120]}`"))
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
        for (path, ref), texts in sorted(LINE_RECORDS.items()):
            for text in sorted(set(texts)):
                if lines.get((path, ref, text), 0) != texts.count(text):
                    wrong.append((path, ref, f"LINE_RECORDS expects it {texts.count(text)} time(s) on the line "
                                             f"`{text}`, and the file has {lines.get((path, ref, text), 0)}"))
    return wrong


def _whys(hits, whole_tree=False):
    """The reasons the tree scan gives for ``hits``."""
    return [why for _, _, why in images_out_of_line(hits, whole_tree)]


def _tree_image_refs():
    import subprocess

    # Bytes, decoded here: text mode would turn a lone carriage return into a
    # newline and split a record.
    out = subprocess.run(["git", "grep", "-I", "-z", "-P", IMAGE_REF.pattern], cwd=ROOT, capture_output=True)
    assert out.returncode in (0, 1), out.stderr.decode("utf-8", "replace")
    return _grep_hits(out.stdout.decode("utf-8"))


def _grep_hits(output):
    """(path, stripped line text, reference) for each reference in `git grep
    -z` output: one record per newline, `<path>\\0<line>`. Only a newline
    ends a record, so a form feed or a Unicode line separator inside a line
    cannot split one and hide what follows it."""
    hits = []
    for record in output.split("\n"):
        if not record:
            continue
        path, separator, text = record.partition("\0")
        assert separator, f"a git grep record with no path separator: {record[:120]!r}"
        for match in IMAGE_REF.finditer(text):
            ref = _clean(match.group(0))
            if _names_an_image(ref):
                hits.append((path, text.strip(), ref))
    return hits


def test_a_grep_record_is_split_only_at_a_newline():
    output = "a.py\0x = 'debian:bookworm'\x0c y = 'python:3.12'\u2028 z = 'rust:1.94'\r w = 'debian:trixie'\r\nb.md\0debian:sid\n"
    assert [(path, ref) for path, _, ref in _grep_hits(output)] == [
        ("a.py", "debian:bookworm"), ("a.py", "python:3.12"), ("a.py", "rust:1.94"), ("a.py", "debian:trixie"),
        ("b.md", "debian:sid")]
    with pytest.raises(AssertionError, match="no path separator"):
        _grep_hits("a.py: debian:bookworm\n")


def test_every_third_party_image_in_the_tree_names_its_digest():
    wrong = images_out_of_line(_tree_image_refs(), whole_tree=True)
    assert not wrong, (
        "these image references can change under the same text; name the tag and its digest "
        "(`python rust/ci/workflow_pins.py write --image <repository>:<tag>` writes them), one digest per "
        "repository:tag, or add a dated record to IMAGE_RECORDS (docs and data, by count) or LINE_RECORDS (any "
        "other file, by the exact text of the line):\n"
        + "\n".join(f"{path}: {ref}: {why}" for path, ref, why in wrong))


def test_records_of_files_that_may_run_what_they_name_are_kept_by_line():
    assert not [key for key in IMAGE_RECORDS if Path(key[0]).suffix not in DATA_SUFFIXES]


def test_every_pgvector_image_in_the_tree_is_the_shipped_base():
    base = _postgres_base()
    assert base, "ops/Dockerfile.pg's base is not pinned"
    shipped = base.group(0).removeprefix("FROM ")
    pgvector = [(path, _repository_ref(ref)) for path, text, ref in _tree_image_refs()
                if _repository_ref(ref).startswith("pgvector/pgvector")
                and path not in IMAGE_GUARDS and (path, ref) not in IMAGE_RECORDS
                and text not in LINE_RECORDS.get((path, ref), ())]
    assert ("ops/Dockerfile.pg", shipped) in pgvector, "the scan did not find ops/Dockerfile.pg's base"
    wrong = [(path, ref) for path, ref in pgvector if ref != shipped]
    assert not wrong, (
        f"these pgvector/pgvector references are not ops/Dockerfile.pg's base {shipped}; "
        f"name that image (CI and tests run the PostgreSQL we ship): {wrong}")



def test_the_postgres_base_is_outside_the_bundle_an_update_compares():
    # Release-mode update recreates PostgreSQL only when Compose's config hash
    # over the downloaded bundle changes, so ops/Dockerfile.pg's pin reaches no
    # user until a release builds a new pseudolife-pg image from it.
    from rust.ci.release_assets import BUNDLE_FILES

    shim = (ROOT / "rust/shim/src/cli/update/release.rs").read_text(encoding="utf-8")
    listed = re.search(r"pub\(crate\) const COMPOSE_FILES: \[&str; \d+\] = \[(.*?)\];", shim, re.S)
    assert listed, "release.rs no longer lists the bundle as COMPOSE_FILES"
    names = re.findall(r'"([^"]+)"', listed[1])
    assert "Dockerfile.extractor" in names and "Dockerfile.extractor" in BUNDLE_FILES
    assert "Dockerfile.pg" not in names and "Dockerfile.pg" not in BUNDLE_FILES

PINNED_EXAMPLE = "pgvector/pgvector:0.8.7-pg18-bookworm@sha256:" + "a" * 64


@pytest.mark.parametrize("ref", [
    "pgvector/pgvector", "pgvector/pgvector:latest", "pgvector/pgvector:0.8.7-pg18-bookworm",
    "docker.io/pgvector/pgvector:pg18", "debian:trixie-slim", "docker.io/library/debian:trixie-slim",
    "python:3.12-slim-bookworm", "rust:1.94-trixie", "moby/buildkit:buildx-stable-1",
    "pgvector/pgvector@sha256:" + "a" * 64,
    "library/debian:trixie-slim", "index.docker.io/library/python:3.12", "registry-1.docker.io/library/rust:1.94",
    "mirror.gcr.io/library/debian:trixie-slim", "mirror.gcr.io/pgvector/pgvector:pg18", "python:latest",
    "debian:bookworm", "debian:sid", "debian:stable", "rust:nightly", "python:pip-slim",
])
def test_image_scan_refuses_a_reference_without_tag_and_digest(ref):
    found = [_clean(m.group(0)) for m in IMAGE_REF.finditer(f"    image: {ref}\n")]
    assert found == [ref]
    assert all(_names_an_image(r) for r in found)
    whys = _whys([("x.py", "line", r) for r in found])
    assert whys and all(why.startswith("names no tag and digest") for why in whys), whys


def test_image_scan_refuses_two_digests_for_one_tag():
    other = PINNED_EXAMPLE.replace("a" * 64, "b" * 64)
    assert images_out_of_line([("a.yml", "a", PINNED_EXAMPLE), ("b.py", "b", PINNED_EXAMPLE)]) == []
    assert _whys([("a.yml", "a", PINNED_EXAMPLE), ("b.py", "b", other)]) == [
        f"names 2 digests: {sorted(['a' * 64, 'b' * 64])}"]
    # A Docker Hub prefix, under any of its spellings, names the same image.
    for prefix in ("docker.io/", "index.docker.io/", "mirror.gcr.io/"):
        whys = _whys([("a.yml", "a", PINNED_EXAMPLE), ("b.py", "b", prefix + other)])
        assert len(whys) == 1 and whys[0].startswith("names 2 digests"), whys
        assert images_out_of_line([("a.yml", "a", PINNED_EXAMPLE), ("b.py", "b", prefix + PINNED_EXAMPLE)]) == []


def test_image_scan_refuses_a_stale_record():
    record = next(iter(IMAGE_RECORDS))
    whys = _whys([], whole_tree=True)  # every record expects at least one hit
    assert whys and all(why.startswith("IMAGE_RECORDS expects") and why.endswith("the tree has 0")
                        for why in whys if "IMAGE_RECORDS" in why), whys
    assert _whys([(record[0], "x", record[1])] * (IMAGE_RECORDS[record] + 1)) == [
        f"IMAGE_RECORDS expects {IMAGE_RECORDS[record]}, the tree has {IMAGE_RECORDS[record] + 1}"]
    assert not images_out_of_line([(record[0], f"line {n}", record[1]) for n in range(IMAGE_RECORDS[record])])


def test_a_line_record_covers_only_the_line_text_it_names():
    (path, ref), texts = sorted(LINE_RECORDS.items())[0]
    assert not images_out_of_line([(path, texts[0], ref)])
    # The same file, reference and count on a line with other text: a mocked
    # name swapped for a real pull, so it is checked like any reference.
    assert _whys([(path, f"docker pull {ref}", ref)]) == [f"names no tag and digest, on the line `docker pull {ref}`"]
    assert _whys([(path, texts[0], ref), (path, texts[0] + " # and one more", ref)]) == [
        f"names no tag and digest, on the line `{texts[0]} # and one more`"]
    # A recorded line the file no longer has is a stale record.
    others = [(p, text, r) for (p, r), lines in LINE_RECORDS.items() for text in lines if (p, r) != (path, ref)]
    data = [(p, "x", r) for (p, r), count in IMAGE_RECORDS.items() for _ in range(count)]
    found = images_out_of_line(others + data, whole_tree=True)
    assert [(p, r) for p, r, _ in found] == [(path, ref)] and "and the file has 0" in found[0][2]


@pytest.mark.parametrize("name", sorted(NOT_IMAGES))
def test_a_profiler_label_is_ignored_only_in_data(name):
    assert images_out_of_line([("evals/results/suite-profile-x.json", "x", name)]) == []
    found = images_out_of_line([("tests/test_x.py", f"run({name!r})", name)])
    assert found and "NOT_IMAGES" in found[0][2]


@pytest.mark.parametrize("ref", ["python:pip-slim", "python:pytest@sha256:" + "a" * 64, "python:pip3"])
def test_a_near_miss_of_a_profiler_label_is_still_an_image(ref):
    found = [_clean(m.group(0)) for m in IMAGE_REF.finditer(f'"{ref}": 1')]
    assert found == [ref] and _names_an_image(ref)
    # Read as an image: unpinned, it is refused; pinned, it must agree with
    # every other pin of its tag.
    other = [("b.py", "b", ref.replace("a" * 64, "b" * 64))] if "@" in ref else []
    whys = _whys([("evals/results/suite-profile-x.json", "x", ref)] + other)
    expected = "names 2 digests" if "@" in ref else "names no tag and digest"
    assert len(whys) == 1 and whys[0].startswith(expected), whys


@pytest.mark.parametrize("text, refs", [
    (f"image: {PINNED_EXAMPLE}\n", [PINNED_EXAMPLE]),
    (f'"--postgres-image", "{PINNED_EXAMPLE}"', [PINNED_EXAMPLE]),
    (f'"debian:trixie-slim@sha256:{"c" * 64} python:3.12-slim-bookworm@sha256:{"d" * 64}"',
     [f"debian:trixie-slim@sha256:{'c' * 64}", f"python:3.12-slim-bookworm@sha256:{'d' * 64}"]),
    ("https://github.com/pgvector/pgvector/archive/refs/tags/v0.8.7.tar.gz", []),
    ("see github.com/pgvector/pgvector.", []),
    ("w3j-daemon-rust:prep pseudolife-daemon-rust:checkout ghcr.io/pseudogiant-xr/pseudolife-pg:18", []),
    ("$RUST_IMAGE:tag ${debian}:x", []),
    ("example/stand-in:1 example/python:3.12", []),
])
def test_image_scan_reads_pinned_references_and_ignores_other_names(text, refs):
    found = [_clean(m.group(0)) for m in IMAGE_REF.finditer(text)]
    found = [ref for ref in found if _names_an_image(ref)]
    assert found == refs
    assert not images_out_of_line([("x", "x", r) for r in found])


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


# A reference behind a `docker://` (an Actions step, a skopeo source) or
# `docker-image://` (a BuildKit named context) transport is still a reference.
@pytest.mark.parametrize("text, ref", [
    ("uses: docker://python:3.12", "python:3.12"),
    ("--build-context base=docker-image://debian:trixie-slim", "debian:trixie-slim"),
    ("skopeo copy docker://docker.io/library/rust:1.94 dir:out", "docker.io/library/rust:1.94"),
])
def test_image_scan_reads_a_reference_behind_a_docker_transport(text, ref):
    found = [_clean(m.group(0)) for m in IMAGE_REF.finditer(text)]
    assert found == [ref]
    assert _whys([("x.py", text, ref)]) == [f"names no tag and digest, on the line `{text}`"]


def test_every_pinned_reference_the_scan_finds_is_one_report_and_write_see():
    """A pin the scan accepts is one `report` checks and `write` moves."""
    from rust.ci import workflow_pins

    seen = {(pin.file, f"{pin.name}:{pin.tag}@sha256:{pin.digest}") for pin in workflow_pins.image_pins()}
    missed = [(path, ref) for path, _, ref in _tree_image_refs()
              if "@sha256:" in ref and path not in workflow_pins.IMAGE_PIN_EXEMPT and (path, ref) not in seen]
    assert not missed, missed


def test_a_line_record_allows_its_line_only_as_often_as_it_lists_it():
    (path, ref), texts = next(iter(LINE_RECORDS.items()))
    hits = [(path, text, ref) for text in texts]
    assert not images_out_of_line(hits)
    assert _whys(hits + [hits[0]]) == [f"names no tag and digest, on the line `{hits[0][1]}`"], \
        "a copy of a recorded line was accepted"
