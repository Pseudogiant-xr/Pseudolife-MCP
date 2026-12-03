"""Retired opt-in Linux disposable-bank proof of the read-only shadow mode.

Its writer was the live Python daemon, which is retired with the frozen
pseudolife_memory package, and update's shadow mode went with it
(changelog.d/2026-12-02-update-shadow-mode-retired.md). The body is deleted
(Git history keeps it); running this file refuses at once, before it imports
anything or creates a database.
"""
from __future__ import annotations

RETIRED = ("this proof is retired: its writer was the live Python daemon, which is "
           "retired with the frozen pseudolife_memory package, and update's shadow mode "
           "went with it (changelog.d/2026-12-02-update-shadow-mode-retired.md); it "
           "refuses before it creates a database")


def proof(binary, out, container, triage=()):
    raise RuntimeError(RETIRED)


if __name__ == "__main__":
    raise SystemExit(RETIRED)
