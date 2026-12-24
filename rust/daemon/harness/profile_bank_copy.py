"""Prepare a copy of a real bank for the CPU profile (``profile-bank.md``).

``dump_complete`` says whether a nightly dump is whole, ``credential_sql``
replaces every live credential in a restored copy, and ``offline_config``
turns off everything in a daemon config that would reach another machine or
write on its own.
"""
from __future__ import annotations

import gzip
import json
from pathlib import Path

DUMP_COMPLETE = b"-- PostgreSQL database dump complete"
# meta rows holding a secret.
META_SECRETS = ("maintainer_secret_v1", "dream_ack_secret_v1")
# Rows that are credentials and nothing else: cleared, never rewritten.
CLEARED_TABLES = ("console_sessions", "console_signin_codes", "maintainer_passkeys",
                  "maintainer_bootstrap", "maintainer_nonces", "rejected_bearers")


def _sql_text(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def credential_sql(secret: str) -> str:
    """One transaction that rewrites every credential to one derived from
    ``secret`` and fails if any live value survives. A stored hash is
    sha256(hex token), as the daemon hashes a bearer or an agent key."""
    s = _sql_text(secret)

    def hashed(kind: str, column: str) -> str:
        token = f"encode(sha256(convert_to({s} || ':{kind}:' || {column}, 'UTF8')), 'hex')"
        return f"encode(sha256(convert_to({token}, 'UTF8')), 'hex')"

    meta_keys = ", ".join(_sql_text(k) for k in META_SECRETS)
    cleared = "\n".join(f"DELETE FROM {t};" for t in CLEARED_TABLES)
    left = " OR ".join(f"EXISTS (SELECT 1 FROM {t})" for t in CLEARED_TABLES)
    return f"""BEGIN;
CREATE TEMP TABLE live_credentials ON COMMIT DROP AS
  SELECT token_hash AS v FROM principals WHERE token_hash IS NOT NULL
  UNION ALL SELECT credential_hash FROM coordination_agents WHERE credential_hash IS NOT NULL
  UNION ALL SELECT value #>> '{{}}' FROM meta WHERE key IN ({meta_keys});
UPDATE principals SET token_hash = {hashed('principal', 'principal')}
  WHERE token_hash IS NOT NULL;
UPDATE principals SET code_hash = NULL, code_expires_at = NULL, paired_code_hash = NULL;
UPDATE coordination_agents SET credential_hash = {hashed('agent', 'agent_id')}
  WHERE credential_hash IS NOT NULL;
UPDATE meta SET value = to_jsonb(encode(sha256(convert_to({s} || ':meta:' || key, 'UTF8')), 'hex'))
  WHERE key IN ({meta_keys});
{cleared}
DO $$ BEGIN
  IF EXISTS (SELECT 1 FROM principals p JOIN live_credentials l ON p.token_hash = l.v)
     OR EXISTS (SELECT 1 FROM coordination_agents a JOIN live_credentials l ON a.credential_hash = l.v)
     OR EXISTS (SELECT 1 FROM meta m JOIN live_credentials l ON m.value #>> '{{}}' = l.v
                WHERE m.key IN ({meta_keys}))
     OR EXISTS (SELECT 1 FROM principals WHERE code_hash IS NOT NULL OR paired_code_hash IS NOT NULL)
     OR {left} THEN
    RAISE EXCEPTION 'the credential rewrite left a live credential';
  END IF;
END $$;
COMMIT;
"""


def offline_config(live: dict) -> dict:
    """``live`` with every outbound path and autonomous writer off: no
    extractor or judge URL (the no-op extractor), no backlog dreams,
    deep-dream ticks, judges, stall notices or release checks, and no key."""
    cfg = json.loads(json.dumps(live or {}))
    memory = cfg.setdefault("memory", {})
    dream = memory.setdefault("dream", {})
    dream.update(enabled=False, stall_notice=False, extractor_base_url="", fallback_base_url="")
    deep = memory.setdefault("deep_dream", {})
    deep.update(auto_tick=False, judges_enabled=False)
    for key in [k for k in deep if k.endswith("_url")]:
        deep[key] = ""
    for section in (dream, deep):
        for key in [k for k in section if k.endswith("api_key")]:
            del section[key]
    cfg.setdefault("updates", {})["check_releases"] = False
    return cfg


def dump_complete(path: Path) -> bool:
    """pg_dump's end marker is among the last lines (read-only stream)."""
    tail = b""
    with gzip.open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            tail = (tail + chunk)[-4096:]
    return DUMP_COMPLETE in tail
