"""Compose hands the dream fallback extractor its own API key.

The fallback extractor sends its own key (``PSEUDOLIFE_DREAM_FALLBACK_API_KEY``)
or none, never the primary's (2026-09-25). The daemon's side is the native
extractor's (rust/daemon/src/dream/), tested there; this pins that Compose
passes the key through to the daemon at all.
"""
from __future__ import annotations


def test_compose_forwards_the_fallback_key_to_the_daemon():
    # Compose passes the daemon only the variables its environment block
    # lists, so without this entry a key set in ops/.env never reaches the
    # Docker daemon and the fallback silently sends none.
    from pathlib import Path

    import yaml

    compose = yaml.safe_load((Path(__file__).resolve().parents[1] / "ops"
                              / "docker-compose.yml").read_text(encoding="utf-8"))
    env = compose["services"]["pseudolife-daemon"]["environment"]
    assert env.get("PSEUDOLIFE_DREAM_FALLBACK_API_KEY") == (
        "${PSEUDOLIFE_DREAM_FALLBACK_API_KEY:-}")
