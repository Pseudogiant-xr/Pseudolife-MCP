"""The extractor image's inputs and the Rust daemon image's ONNX Runtime are pinned.

A floating base tag or an unverified download lets the bytes a user builds
change under the same Dockerfile. (The Rust daemon's own base images are
not pinned here; they only have to name one Debian release.) Each guard has a near-miss test that feeds
it the unpinned form and expects a refusal.
"""
import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
EXTRACTOR = ROOT / "ops" / "Dockerfile.extractor"
GUIDE = ROOT / "docs/guide/dreaming.md"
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
    # One stage: a download stage keeps the model in the build cache a second
    # time, which filled the disk of a first install (issue #2732).
    assert len(froms) == 1, "FROM"
    for line in froms:
        assert DIGEST_FROM.match(line), f"base image not pinned by digest: {line}"
    assert HF_REVISION_URL.match(_arg(text, "MODEL_URL")), "MODEL_URL must name a revision, not a branch"
    assert SHA256.match(_arg(text, "MODEL_SHA256")), "MODEL_SHA256"
    fetch = next(line for line in lines if line.startswith("RUN ") and "$MODEL_URL" in line)
    download, _, check = fetch.partition(" && ")
    assert "-o /models/extractor.gguf" in download, "download target"
    assert check.startswith('{ echo "${MODEL_SHA256} /models/extractor.gguf" | sha256sum -c - || {'), "sha256sum check"
    # A MODEL_URL override without its hash is refused with the fix named.
    assert "MODEL_SHA256=<its sha256>" in check and check.endswith("exit 1; }; }"), "mismatch message"


def assert_lighter_model_pinned(text):
    """The guide's smaller model is pinned the same way, with its own hash."""
    url = re.search(r"^PSEUDOLIFE_EXTRACTOR_MODEL_URL=(\S+)$", text, re.MULTILINE)
    sha = re.search(r"^PSEUDOLIFE_EXTRACTOR_MODEL_SHA256=(\S+)$", text, re.MULTILINE)
    assert url and HF_REVISION_URL.match(url.group(1)), "alternative MODEL_URL"
    assert sha and SHA256.match(sha.group(1)), "alternative MODEL_SHA256"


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
_DIGEST = r"(?:@sha256:[0-9a-f]{64})?"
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
    return re.search(rf"FROM debian:({_RELEASE})-slim\n", text).group(1)


def _other_release(text):
    return next(r for r in DEBIAN_RELEASES if r != _current_release(text))


def test_daemon_rust_stages_share_one_debian_release():
    assert_daemon_rust_one_debian_suite(DAEMON_RUST.read_text(encoding="utf-8"))


# Each takes the real file and the release it does not use. Every result
# must differ from the input and be refused.
SUITE_MUTATIONS = {
    "builder-other": (r"FROM rust:([0-9.]+)-\w+ AS builder", r"FROM rust:\1-{other} AS builder"),
    "builder-lowercase-other": (r"FROM rust:([0-9.]+)-\w+ AS builder", r"from rust:\1-{other} AS builder"),
    "runtime-other": (r"FROM debian:\w+-slim\n", "FROM debian:{other}-slim\n"),
    "inputs-other": (r"FROM debian:\w+-slim AS runtime-inputs", "FROM debian:{other}-slim AS runtime-inputs"),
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
    "floating-base": (r"FROM debian:\w+-slim\n", "FROM debian:stable-slim\n"),
    "unknown-from-flag": (r"FROM debian:(\w+)-slim\n", r"FROM --squash debian:\1-slim\n"),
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
    "lowercase-from": (r"FROM debian:(\w+)-slim\n", r"from debian:\1-slim\n"),
    "digest-pinned-base": (r"FROM debian:(\w+)-slim\n", r"FROM debian:\1-slim@sha256:" + "0" * 64 + "\n"),
    "platform-flag": (r"FROM rust:([0-9.]+-\w+) AS builder", r"FROM --platform=$BUILDPLATFORM rust:\1 AS builder"),
    "mount-options-reordered": (r"--mount=type=cache,id=(w3j-cargo-target-\w+),target=/build/rust/target,sharing=locked",
                                r"--mount=type=cache,target=/build/rust/target,sharing=locked,id=\1"),
    "apt-whitespace": (r"(/opt/pgdg/pgdg\.gpg\] https://apt\.postgresql\.org/pub/repos/apt) (\w+-pgdg) main",
                       r"\1  \2  main"),
    "comment-quotes-another-release": (r"(FROM debian:\w+-slim\n)",
                                       "# was: deb https://apt.postgresql.org/pub/repos/apt {other}-pgdg main\n\\1"),
}


@pytest.mark.parametrize("form", SUITE_NEAR_MISSES)
def test_one_debian_release_guard_accepts_equivalent_forms(form):
    pattern, replacement = SUITE_NEAR_MISSES[form]
    text = DAEMON_RUST.read_text(encoding="utf-8")
    changed, count = re.subn(pattern, replacement.replace("{other}", _other_release(text)), text, count=1)
    assert count == 1 and changed != text, form
    assert_daemon_rust_one_debian_suite(changed)


PG_BASE = re.compile(rf"^FROM pgvector/pgvector:(\d+\.\d+\.\d+)-pg(\d+)-(?:{_RELEASE})$", re.MULTILINE)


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
    assert _postgres_base(), "ops/Dockerfile.pg must name pgvector, PostgreSQL major and Debian release"


@pytest.mark.parametrize("base", [
    "pgvector/pgvector:pg18", "pgvector/pgvector:pg18-bookworm", "pgvector/pgvector:0.8.7-pg18",
    "pgvector/pgvector:0.8.7-pg18-stable", "pgvector/pgvector:0.8-pg18-bookworm", "postgres:18-bookworm",
])
def test_postgres_release_guard_rejects_a_floating_or_foreign_base(base):
    assert not PG_BASE.match(f"FROM {base}")


# Every pgvector/pgvector image in the tree (CI services, harness defaults,
# compose files, docs) is the one ops/Dockerfile.pg builds on, because a test
# against an unpinned tag runs whatever upstream published last, not the
# PostgreSQL, pgvector and glibc we ship. A reference is the image name not
# followed by a path segment (the GitHub source URL is not an image).
PGVECTOR_REF = re.compile(r"pgvector/pgvector(?![\w/.-])(?::[^\s\"'`()\[\],]*)?(?:@sha256:[0-9a-f]{64})?")
# Exact (file, reference) pairs that are not images CI runs: dated records
# that say what was true when written, and patterns or placeholders naming
# the tag's shape. A new reference in any of these files is still checked.
PGVECTOR_RECORDS = {
    "CHANGELOG.md": {"pgvector/pgvector:pg18"},
    "docs/specs/2026-06-10-v0.2-phase1-daemon-postgres-plan.md": {"pgvector/pgvector:pg16"},
    "docs/specs/2026-06-22-graph-foundation-plan.md": {"pgvector/pgvector:pg16"},
    "evals/data/judge_eval_20260816.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-20260816.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-caution-20260831.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-effort-20260831.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-qwen38-20260817.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-qwen38-thinking-20260817.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-qwen38-thinklow-20260817.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-qwen38-thinklow-smoke-20260817.json": {"pgvector/pgvector:pg16"},
    "evals/results/judge-ladder-qwen38-xhigh-20260817.json": {"pgvector/pgvector:pg16"},
    "rust/daemon/harness/goldens/w2e-slots.json": {"pgvector/pgvector:pg16"},
    "ops/Dockerfile.daemon-rust": {"pgvector/pgvector:<pgvector>-pgNN-<release>"},
    "rust/daemon/test_container.py": {"pgvector/pgvector:"},
}
# This file holds the refusal cases as data and runs no image.
PGVECTOR_GUARD = "tests/test_image_supply_chain_pins.py"


def pgvector_refs_out_of_line(hits, shipped):
    """(path, reference) pairs that neither name the shipped base nor are a known record."""
    wrong = []
    for path, ref in hits:
        image = ref.split("@", 1)[0]
        if image == shipped or path == PGVECTOR_GUARD or ref in PGVECTOR_RECORDS.get(path, ()):
            continue
        wrong.append((path, ref))
    return wrong


def _tree_pgvector_refs():
    import subprocess

    out = subprocess.run(["git", "grep", "-I", "-n", "-o", "-P", PGVECTOR_REF.pattern],
                         cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    assert out.returncode in (0, 1), out.stderr
    hits = []
    for line in out.stdout.splitlines():
        path, _lineno, ref = line.split(":", 2)
        hits.append((path, ref))
    return hits


def test_every_pgvector_image_in_the_tree_is_the_shipped_base():
    base = _postgres_base()
    assert base, "ops/Dockerfile.pg's base is not pinned"
    shipped = base.group(0).removeprefix("FROM ")
    hits = _tree_pgvector_refs()
    assert ("ops/Dockerfile.pg", shipped) in hits, "the scan did not find ops/Dockerfile.pg's base"
    wrong = pgvector_refs_out_of_line(hits, shipped)
    assert not wrong, (
        f"these pgvector/pgvector references are not ops/Dockerfile.pg's base {shipped}; "
        f"name that tag (CI and tests run the PostgreSQL we ship): {wrong}")


SHIPPED_EXAMPLE = "pgvector/pgvector:0.8.7-pg18-bookworm"


@pytest.mark.parametrize("ref", [
    "pgvector/pgvector", "pgvector/pgvector:latest", "pgvector/pgvector:pg18",
    "pgvector/pgvector:pg18-bookworm", "pgvector/pgvector:0.8.7-pg18-trixie",
    "docker.io/pgvector/pgvector:pg18",
])
def test_pgvector_scan_refuses_a_floating_or_disagreeing_reference(ref):
    found = [m.group(0) for m in PGVECTOR_REF.finditer(f"    image: {ref}\n")]
    assert found and pgvector_refs_out_of_line([(".github/workflows/x.yml", r) for r in found], SHIPPED_EXAMPLE)


@pytest.mark.parametrize("text, refs", [
    (f"image: {SHIPPED_EXAMPLE}\n", [SHIPPED_EXAMPLE]),
    (f'"--postgres-image", "{SHIPPED_EXAMPLE}"', [SHIPPED_EXAMPLE]),
    (f"image: {SHIPPED_EXAMPLE}@sha256:{'a' * 64}\n", [f"{SHIPPED_EXAMPLE}@sha256:{'a' * 64}"]),
    ("https://github.com/pgvector/pgvector/archive/refs/tags/v0.8.7.tar.gz", []),
    ("see github.com/pgvector/pgvector.", []),
])
def test_pgvector_scan_accepts_the_shipped_base_and_ignores_source_urls(text, refs):
    found = [m.group(0) for m in PGVECTOR_REF.finditer(text)]
    assert found == refs
    assert not pgvector_refs_out_of_line([("x", r) for r in found], SHIPPED_EXAMPLE)


def test_extractor_image_inputs_are_pinned():
    assert_extractor_pinned(EXTRACTOR.read_text(encoding="utf-8"))


def test_the_lighter_model_of_the_guide_is_pinned():
    text = GUIDE.read_text(encoding="utf-8")
    assert_lighter_model_pinned(text)
    for mutated in (re.sub(r"/resolve/[0-9a-f]{40}/gemma", "/resolve/main/gemma", text),
                    re.sub(r"(MODEL_SHA256=[0-9a-f]{8})[0-9a-f]{56}", r"\1", text)):
        assert mutated != text
        with pytest.raises(AssertionError):
            assert_lighter_model_pinned(mutated)


def test_the_extractor_service_runs_the_pinned_image_and_model():
    import yaml

    text = EXTRACTOR.read_text(encoding="utf-8")
    service = yaml.safe_load((ROOT / "ops/docker-compose.yml").read_text(encoding="utf-8"))["services"]["pseudolife-extractor"]
    assert "build" not in service
    assert f"FROM {service['image']}\n" in text
    for name in ("MODEL_URL", "MODEL_SHA256"):
        variable = f"PSEUDOLIFE_EXTRACTOR_{name}"
        assert service["environment"][variable] == f"${{{variable}:-{_arg(text, name)}}}", name


def test_daemon_rust_onnx_runtime_is_hash_checked_without_python():
    assert_daemon_rust_ort_pinned(DAEMON_RUST.read_text(encoding="utf-8"))


def test_daemon_rust_drops_python_era_variables():
    # Nothing in the Rust daemon or the native client reads these; the
    # offline ones misled, since the model provisioner downloads over HTTPS.
    text = DAEMON_RUST.read_text(encoding="utf-8")
    for name in ("CUDA_VISIBLE_DEVICES", "HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE"):
        assert name not in text, name


EXTRACTOR_MUTATIONS = {
    "download-stage": (r"(FROM ghcr[^\n]*)", r"\1 AS fetch\nFROM ghcr.io/x/y@sha256:" + "0" * 64),
    "floating-server": (r"ghcr\.io/ggml-org/llama\.cpp:\S+", "ghcr.io/ggml-org/llama.cpp:server"),
    "branch-model": (r"/resolve/[0-9a-f]{40}/pseudolife", "/resolve/main/pseudolife"),
    "no-check": (r" \\\n    && \{ echo \"\$\{MODEL_SHA256\}[^\n]*\n[^\n]*", ""),
    "silent-mismatch": (r" \\\n         \|\| \{ echo [^\n]*", "; }"),
    "short-hash": (r"ARG MODEL_SHA256=[0-9a-f]{64}", "ARG MODEL_SHA256=3d5930dd"),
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
        r"FROM debian:\w+-slim AS runtime-inputs",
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
