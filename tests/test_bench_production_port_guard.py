"""No bench endpoint may default to a production shim port without an override.

:8082 is the deployed Claude CLI shim (``ops/install-shim-autostart.ps1``
defaults ``-Port 8082``; the daemon routes dream extraction through it) and
:8086 the deployed Codex shim (``ops/install.ps1`` picks it for the codex
modes). A bench endpoint pinned to one of those measures whatever model and
system prompt the live shim was launched with — a configuration the run does
not choose. The failure is quiet: the incumbent answers ``/v1/models``, so the
harness's reachability probe passes and the artifact looks clean. Verified
live 2026-09-05 — :8082 returned 200 and advertised the model id ``extractor``,
exactly the id these entries request.

Defaults deliberately stay on those ports (that is where the shims really run,
and changing them would invalidate committed results). What this pins is that
each one is REDIRECTABLE, and that the set of such entries is exactly the
declared set — so a new rung added on :8082 with no override fails here rather
than silently benchmarking production.

The frozen Python ladder and LongMemEval harnesses this guard also covered
were deleted with the Python evals; the retained tau2-bench adapter is the
harness left, and it declares no production-port entry at all.
"""
import contextlib
import importlib
import os
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "evals"))

import taubench_adapter as taubench      # noqa: E402

PRODUCTION_PORTS = {
    ":8082": "deployed Claude shim (ops/install-shim-autostart.ps1)",
    ":8086": "deployed Codex shim (ops/install.ps1)",
}

# The tau2-bench adapter has NO entry on a production port and must never
# gain one: its agent endpoint is the emulating Claude shim launched on the
# eval port :8092, redirectable via PSEUDOLIFE_BENCH_TAUBENCH_AGENT_URL, and
# its user endpoint is the bench Qwen server. The empty expected set is the
# assertion — a default that drifts onto :8082/:8086 fails
# test_production_port_entries_are_exactly_the_declared_set below.
TAUBENCH_EXPECTED: dict[str, str] = {}
TAUBENCH_VARS = ("PSEUDOLIFE_BENCH_TAUBENCH_AGENT_URL",
                 "PSEUDOLIFE_BENCH_QWEN_URL")
ALL_VARS = sorted(TAUBENCH_VARS)

SENTINEL = "http://127.0.0.1:9099/v1"


def _on_production_port(url: str) -> bool:
    return any(p in url for p in PRODUCTION_PORTS)


@contextlib.contextmanager
def _reloaded(module, **env):
    """Reimport ``module`` under a controlled endpoint env.

    The harness resolves its overrides at import time (matching the
    long-standing ``PSEUDOLIFE_BENCH_QWEN_URL`` convention), so exercising an
    override means reimporting. Restores both the env and the module.
    """
    names = set(ALL_VARS) | set(env)
    saved = {k: os.environ.get(k) for k in names}
    try:
        for k in names:
            os.environ.pop(k, None)
        os.environ.update(env)
        yield importlib.reload(module)
    finally:
        for k in names:
            os.environ.pop(k, None)
            if saved.get(k) is not None:
                os.environ[k] = saved[k]
        importlib.reload(module)


def _taubench_endpoints(mod):
    return {"agent": mod.AGENT_URL, "user": mod.USER_URL}


HARNESSES = [
    pytest.param(taubench, _taubench_endpoints, TAUBENCH_EXPECTED,
                 id="taubench_adapter.endpoints"),
]


@pytest.mark.parametrize("module,endpoints,expected", HARNESSES)
def test_production_port_entries_are_exactly_the_declared_set(
        module, endpoints, expected):
    """A new entry added on :8082/:8086 fails here until it declares a var."""
    with _reloaded(module) as mod:
        found = {n for n, url in endpoints(mod).items()
                 if _on_production_port(url)}
    assert found == set(expected), (
        f"entries on a production shim port changed: {found ^ set(expected)}. "
        "Give each one an env override and declare it here, or move it off "
        f"the port. Production ports: {PRODUCTION_PORTS}")


@pytest.mark.parametrize("module,endpoints,expected", HARNESSES)
def test_every_production_port_entry_is_redirectable(
        module, endpoints, expected):
    for name, var in expected.items():
        with _reloaded(module, **{var: SENTINEL}) as mod:
            assert endpoints(mod)[name] == SENTINEL, (
                f"{name} ignored {var} — it would still hit "
                f"{endpoints(mod)[name]}")


@pytest.mark.parametrize("module,endpoints,expected", HARNESSES)
def test_defaults_are_unchanged_when_no_var_is_set(
        module, endpoints, expected):
    """The fix must not move any default — committed results depend on them."""
    with _reloaded(module) as mod:
        for name in expected:
            assert _on_production_port(endpoints(mod)[name])


def test_taubench_agent_endpoint_is_redirectable_and_off_production():
    """The taubench entry declares no production-port endpoint, so the
    parametrized redirect test is vacuous for it — this covers the override
    directly, and pins the default onto the eval port rather than a shim
    port a live launch already owns."""
    with _reloaded(taubench) as mod:
        assert ":8092" in mod.AGENT_URL
        assert not _on_production_port(mod.AGENT_URL)
    with _reloaded(taubench,
                   PSEUDOLIFE_BENCH_TAUBENCH_AGENT_URL=SENTINEL) as mod:
        assert mod.AGENT_URL == SENTINEL
