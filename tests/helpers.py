"""Small test utilities shared across otherwise unrelated suites.

Lives here rather than in ``conftest.py`` because these are plain callables,
not pytest fixtures: importing them explicitly keeps each test file honest
about what it depends on. The console app's ASGI driver lives in
``tests/asgi_helpers.py``.
"""
from __future__ import annotations

import os
import re


def pg_reachable(url: str, timeout: float = 3.0) -> bool:
    """Whether the bench Postgres answers — the PG suites' skip gate.

    Returns ``False`` for an absent server unless
    ``PSEUDOLIFE_REQUIRE_TEST_POSTGRES=1``; RAISES ``PostgresAuthError``
    for a server that answered but rejected the credentials (that is a
    misconfiguration, never a skip). ``psycopg`` is imported here rather
    than at module scope so a machine without it can still import this
    module for the non-PG helpers; every caller gates itself with
    ``pytest.importorskip("psycopg")`` first.
    """
    import psycopg

    from tests.pg_defaults import (
        PostgresAuthError,
        PostgresSetupError,
        PostgresUnavailableError,
        RedactedUrl,
        auth_failure_message,
        is_auth_failure,
        is_server_unavailable,
        setup_failure_message,
    )

    # pytest prints this frame's arguments in the report when the error
    # below escapes; the redacting repr keeps the password out of it.
    url = RedactedUrl(url)
    try:
        with psycopg.connect(url, connect_timeout=timeout):
            return True
    except Exception as exc:  # noqa: BLE001
        if is_auth_failure(exc):
            # A reachable server that rejects the password is a
            # misconfiguration, never "not reachable" — surface it. `from
            # None`: psycopg's own frames carry the full conninfo (password
            # included) as an argument, and the FATAL text is in our message.
            raise PostgresAuthError(
                auth_failure_message(url.host, exc, url)
            ) from None
        if is_server_unavailable(exc):
            if os.environ.get("PSEUDOLIFE_REQUIRE_TEST_POSTGRES") == "1":
                # Do not include the raw connection error or DSN: drivers
                # may include credentials in either.
                raise PostgresUnavailableError(
                    "Test PostgreSQL is required but unavailable"
                ) from None
            return False
        raise PostgresSetupError(
            setup_failure_message(url.host, exc, url)
        ) from None


def private_bank_name(base: str, label: str) -> str:
    """``base`` with ``label`` inserted before the run's pid suffix, which
    stays last (``..._<label>_123``, or ``..._<label>_wsl123`` inside WSL;
    see pg_defaults.PID_NAMESPACE), so pruning still reads the pid; a base
    without one gets ``_<label>`` appended."""
    pattern = r"_((?:wsl)?\d+)$"
    if re.search(pattern, base):
        return re.sub(pattern, rf"_{label}_\1", base)
    return f"{base}_{label}"
