"""The paste-ready stack accounts for every upstream service and runtime option."""
from __future__ import annotations

import copy
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
STACK = ROOT / "ops/docker-compose.stack.yml"
SIDECAR = ROOT / "ops/docker-compose.stack-extractor.yml"
DAEMON = "pseudolife-daemon"
EXTRACTOR = "pseudolife-extractor"
EXTRACTOR_MODEL = "pseudolife_extractor_model"


class _ComposeLoader(yaml.SafeLoader):
    """Safe YAML plus Compose's ``!reset`` merge tag (the Rust overlay's
    ``build: !reset null``), read as the value it resets to."""


_ComposeLoader.add_constructor("!reset", lambda loader, node: None)


def load(path):
    return yaml.load(path.read_text(encoding="utf-8"), Loader=_ComposeLoader)


def release_version():
    """The release version's native authority (rust/ci/release_version.py)."""
    from rust.ci import release_version as authority
    return authority.read(ROOT)


def expected_stack():
    base = load(ROOT / "ops/docker-compose.yml")
    expected = copy.deepcopy(base)
    del expected["services"][EXTRACTOR]
    del expected["volumes"][EXTRACTOR_MODEL]
    for service in expected["services"].values():
        # The daemon has none since the Python image retired.
        service.pop("build", None)
    ghcr = load(ROOT / "ops/docker-compose.ghcr.yml")
    # Image replacement is the only supported overlay difference. A new
    # runtime override must be accounted for here rather than silently lost.
    assert set(ghcr) == {"services"}, "unhandled GHCR overlay top-level settings"
    assert set(ghcr["services"]) == set(expected["services"]), "unhandled GHCR overlay services"
    for service in ghcr["services"].values():
        assert set(service) == {"image"}, "unhandled GHCR overlay runtime settings"
    # The overlay and the stack both name this release's PostgreSQL image
    # literally (issue #2224).
    pg_release = ghcr["services"]["pseudolife-pg"]["image"].rsplit(":18-", 1)[1]
    assert pg_release == release_version(), "the GHCR overlay names another release's PostgreSQL image"
    expected["services"]["pseudolife-pg"]["image"] = ghcr["services"]["pseudolife-pg"]["image"]
    daemon = expected["services"][DAEMON]
    daemon["image"] = ghcr["services"][DAEMON]["image"]
    # Only the extractor defaults differ: the local extractor is opt-in.
    daemon["environment"].update({
        "PSEUDOLIFE_DREAM_BASE_URL": "${PSEUDOLIFE_DREAM_BASE_URL:-}",
        "PSEUDOLIFE_DREAM_EXTRACTOR_MODE": "${PSEUDOLIFE_DREAM_EXTRACTOR_MODE:-primary}",
    })
    # The Rust release overlay the updater applies: the stack runs the Rust
    # daemon (the Python daemon is retired). Every setting of the overlay is
    # accounted for here, so a new one cannot be silently lost.
    rust = load(ROOT / "ops/docker-compose.rust-ghcr.yml")
    assert set(rust) == {"services", "volumes"}, "unhandled Rust overlay top-level settings"
    assert set(rust["services"]) == {DAEMON}, "unhandled Rust overlay services"
    overlay = rust["services"][DAEMON]
    assert set(overlay) == {"pull_policy", "build", "image", "labels", "environment", "volumes"},         "unhandled Rust overlay runtime settings"
    # The overlay requires an explicit tag the updater supplies; the stack is
    # pasted by hand, so it defaults to this release, which the cut moves.
    image, _ = overlay["image"].split(":${", 1)
    daemon["image"] = f"{image}:${{PSEUDOLIFE_IMAGE_TAG:-{release_version()}}}"
    # A pinned version needs no re-pull on every redeploy, and the stack builds nothing.
    assert overlay["pull_policy"] == "always" and overlay["build"] is None
    daemon["labels"] = dict(overlay["labels"])
    # The one deliberate difference: the stack has no documents folder. Its
    # `~` would resolve under whichever account the stack manager runs
    # Compose as, not the operator's, so a later `pseudolife-mcp update`
    # (which binds the operator's folder) would refuse the mismatch. Without
    # a documents directory every ingest is refused (`no_document_roots`).
    environment = dict(overlay["environment"])
    assert environment.pop(DOCUMENT_ROOTS) == "/documents", "unhandled Rust overlay documents setting"
    volumes = [v for v in overlay["volumes"] if v != DOCUMENTS_MOUNT]
    assert len(volumes) == len(overlay["volumes"]) - 1, "unhandled Rust overlay documents mount"
    daemon["environment"].update(environment)
    daemon["volumes"] = [*daemon["volumes"], *volumes]
    expected["volumes"].update(rust["volumes"])
    return expected


DOCUMENT_ROOTS = "PSEUDOLIFE_DAEMON_DOCUMENT_ROOTS"
DOCUMENTS_MOUNT = "~/.pseudolife-mcp/documents:/documents:ro"


def test_the_stack_mounts_no_documents_folder():
    daemon = load(STACK)["services"][DAEMON]
    assert DOCUMENT_ROOTS not in daemon["environment"]
    assert not any(":/documents" in volume for volume in daemon["volumes"])


def test_stack_matches_every_upstream_runtime_setting():
    # Whole-document comparison pins service names, all env keys/defaults,
    # volumes (including legacy overrides), ports, health, caps and logging.
    assert load(STACK) == expected_stack()
    stack = load(STACK)
    assert stack["name"] == "pseudolife-mcp"
    for service in stack["services"].values():
        assert service["image"].startswith("ghcr.io/pseudogiant-xr/")
        assert not ({"build", "extends", "env_file"} & service.keys())
    assert "include" not in stack
    # The Rust daemon, labelled as the updater recognises it.
    assert stack["services"][DAEMON]["image"].startswith("ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:")
    assert stack["services"][DAEMON]["labels"] == {"org.pseudolife.engine": "rust"}


def test_opt_in_sidecar_accounts_for_the_remaining_upstream_service():
    base = load(ROOT / "ops/docker-compose.yml")
    sidecar = load(SIDECAR)
    assert sidecar == {"services": {EXTRACTOR: base["services"][EXTRACTOR]},
                       "volumes": {EXTRACTOR_MODEL: base["volumes"][EXTRACTOR_MODEL]}}
    assert set(load(STACK)["services"]) | set(sidecar["services"]) == set(base["services"])


def test_ghcr_runtime_additions_are_not_silently_ignored(monkeypatch):
    original = load

    def with_extra_setting(path):
        document = original(path)
        if path.name == "docker-compose.ghcr.yml":
            document["services"][DAEMON]["environment"] = {"NEW_RUNTIME_SETTING": "fixture"}
        return document

    monkeypatch.setitem(expected_stack.__globals__, "load", with_extra_setting)
    with pytest.raises(AssertionError, match="GHCR overlay"):
        expected_stack()
