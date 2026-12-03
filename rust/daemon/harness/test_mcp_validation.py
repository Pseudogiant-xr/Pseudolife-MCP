"""Keep the committed MCP validation table tied to the pinned SDK's types."""
import json
from pathlib import Path

import pytest

import mcp_validation_schema as schema

TABLE = Path(__file__).resolve().parents[1] / 'src/mcp/validation-schema.json'


def test_recorded_shapes_match_the_pinned_sdk():
    recorded = json.loads(TABLE.read_text(encoding='utf-8'))
    generated = schema.generate()
    for key in ('requests', 'handlers', 'notifications', 'sealed_state_methods'):
        assert recorded[key] == generated[key]


def test_generated_table_preserves_core_url_constraints():
    from mcp.types import Root
    from pydantic import ValidationError
    table = schema.generate()
    uri = table['handlers']['definitions']['Root']['properties']['uri']
    assert uri['x-allowed-schemes'] == ['file']
    Root(uri='file:///fixture')
    with pytest.raises(ValidationError):
        Root(uri='https://example.test/resource')


def test_generator_refuses_unreviewed_core_version(monkeypatch):
    version = schema.importlib.metadata.version
    monkeypatch.setattr(schema.importlib.metadata, 'version',
                        lambda name: '99.0.0' if name == 'pydantic-core' else version(name))
    with pytest.raises(AssertionError, match='pydantic-core'):
        schema.generate()
