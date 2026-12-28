"""The single pin on ``SCHEMA_META_VERSION``.

One literal, one test. It exists as a deliberate tripwire: a schema bump
must fail here first, so the author is walked through the rest of the
shipping checklist before the suite goes green again.

There is deliberately no ``>=`` ladder of per-version files behind it. A
``SCHEMA_META_VERSION >= 27`` assertion compares one literal against
another literal in the same repo — it can only fail if someone edits the
constant downward, which is not a failure mode anyone has. The question
those files looked like they answered ("did every version between the
first and the current one really happen?") is answered for real by
``tests/test_release_ux.py`` (the configuration.md history table must
have a row per version, gap-detected, topping out at
``SCHEMA_META_VERSION``) and ``tests/test_atlas_currency.py``
(``docs/atlas/atlas.json`` ``meta.schema`` plus its own migration-list gap
check).
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

from rust.daemon.harness.gen_schema_sql import load_schema_plan

SCHEMA_META_VERSION = load_schema_plan()["schema_version"]

# Bump this literal in the same commit that bumps SCHEMA_META_VERSION.
CURRENT_SCHEMA = 62

_CHECKLIST = """\
SCHEMA_META_VERSION is v{actual}, this pin says v{pinned}.

If you just bumped the schema, this is the tripwire doing its job. Update
CURRENT_SCHEMA above to {actual} and land the rest of the bump in the same
change:

  1. docs/guide/tools.md capabilities table (schema version claim).
  2. docs/guide/configuration.md — the DSN row AND a new row in the
     version-history table (both pinned by tests/test_release_ux.py; the
     history table is gap-detected, so the row is not optional).
  3. A changelog.d/ fragment that mentions `v{actual}`
     (pinned by tests/test_release_ux.py).
  4. docs/atlas/atlas.json — `meta.schema`, plus RE-VERIFY the affected
     storage cards rather than only renumbering
     (pinned by tests/test_atlas_currency.py, which also gap-checks the
     schemaN migration list).
  5. `python ops/gen_llms_txt.py` after any README/docs/guide edit
     (tests/test_llms_txt.py pins the generated llms-full.txt).
  6. The version header in schema.sql and the final version stamp in
     schema_plan.json. Derive schema_meta.rs with
     `python rust/daemon/harness/gen_schema_sql.py`, then run its `--check`.
     Update the shim's transfer schema literals (pinned below by
     test_rust_shim_transfer_pins_the_same_schema_version), the schema
     startup golden, and every parity golden that digests the catalog or
     dumps a bank (dream cursors, daemon run.py rows, graph store,
     principals, and the CLI harness w1c rows whose goldens carry a bank
     dump or export: transfer, invite, maintainer at least),
     re-recorded on both OSes — the parity register (rust/parity/) names the pin.

And test the behaviour the bump added BESIDE ITS CONSUMER — or, if it is
pure DDL shape and nothing reads it yet, add a row to
tests/test_schema_ddl_shape.py. Do not add a new tests/test_schema_vNN.py.
"""


def test_schema_meta_version_is_pinned():
    assert SCHEMA_META_VERSION == CURRENT_SCHEMA, _CHECKLIST.format(
        actual=SCHEMA_META_VERSION, pinned=CURRENT_SCHEMA)


# The native export still carries a schema-version literal. Import reuses
# the daemon's native SQL, plan and metadata instead. The v56 bump
# (2026-10-17) left them at 55 and every Parity export/import row refused
# the bank; this pins them so the next bump fails here first.
_SHIM = Path(__file__).resolve().parents[1] / "rust" / "shim" / "src" / "cli"
_SHIM_SCHEMA_LITERALS = (
    (_SHIM / "transfer" / "export.rs", r'const BUILD_SCHEMA: &str = "(\d+)";'),
)


@pytest.mark.parametrize("path,pattern", _SHIM_SCHEMA_LITERALS,
                         ids=[p.name for p, _ in _SHIM_SCHEMA_LITERALS])
def test_rust_shim_transfer_pins_the_same_schema_version(path, pattern):
    found = re.findall(pattern, path.read_text(encoding="utf-8"))
    assert found, f"{path.name}: schema literal {pattern!r} not found"
    assert {int(v) for v in found} == {SCHEMA_META_VERSION}, (
        f"{path.name} says schema {found}, SCHEMA_META_VERSION is "
        f"{SCHEMA_META_VERSION}: bump the literal with the schema")


def test_rust_shim_import_reuses_native_schema():
    source = (_SHIM / "transfer" / "schema.rs").read_text(encoding="utf-8")
    for artifact in ("schema_meta.rs", "schema.sql", "schema_plan.json"):
        assert f'"../../../../daemon/src/storage/{artifact}"' in source
    assert re.search(r"super::schema::ensure\(client\)\s*\.await",
                     (_SHIM / "transfer" / "import.rs").read_text(encoding="utf-8"))
