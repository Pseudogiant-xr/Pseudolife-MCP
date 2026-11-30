"""The board's refusal of credential-shaped text is documented where
operators read it.

The board refuses credential-shaped text in a message body, a status line or
a lease purpose, because each outlives the mistake (the audit log keeps a
body for its retention window; a status or purpose is hashed into the chain
for good). The refusal itself is the daemon's (rust/daemon/src/board/),
tested there; the core tool manifest has no room for the contract, so the
configuration guide carries it.
"""
from __future__ import annotations

from pathlib import Path


def test_the_refusal_is_documented_where_operators_read_it():
    """The core tool manifest has no room for it (11,495 of 11,500
    characters), so the configuration guide carries the contract."""
    guide = (Path(__file__).resolve().parents[1] / "docs" / "guide"
             / "configuration.md").read_text(encoding="utf-8")
    assert "secret_like_body" in guide and "board-audit redact" in guide
