"""The suite's default embedder (tests/fake_embedder.py) and how conftest
chooses between it and the real weights. Only the real_model tests, and
the self-check that runs under PSEUDOLIFE_TEST_EMBEDDER=real, load a model."""

from __future__ import annotations

import itertools

import numpy as np
import pytest

import tests.conftest as suite
from tests import fake_embedder
from tests.fake_embedder import FakeSentenceTransformer, is_known

QWEN = "Qwen/Qwen3-Embedding-0.6B"
MINILM = "all-MiniLM-L6-v2"
QUERY_PREFIX = (
    "Instruct: Given a web search query, retrieve relevant passages that "
    "answer the query\nQuery:"
)


def _unit(model, texts):
    return model.encode(texts, normalize_embeddings=True)


def test_identical_text_gives_identical_vectors_in_every_instance():
    first = _unit(FakeSentenceTransformer(QWEN), ["the bench runs on 5433"])
    again = _unit(FakeSentenceTransformer(QWEN), ["the bench runs on 5433"])
    assert np.array_equal(first, again)


def test_known_models_report_their_real_dimensions():
    assert FakeSentenceTransformer(QWEN).get_sentence_embedding_dimension() == 1024
    assert FakeSentenceTransformer(MINILM).get_sentence_embedding_dimension() == 384
    assert _unit(FakeSentenceTransformer(QWEN), ["x"]).shape == (1, 1024)
    assert not is_known("some/local-snapshot-path")


def test_shared_words_raise_similarity():
    vecs = _unit(FakeSentenceTransformer(QWEN), [
        "the user prefers coffee in the morning",
        "the user prefers tea in the morning",
        "postgres listens on port 5433",
    ])
    sims = vecs @ vecs.T
    assert sims[0, 1] > sims[0, 2]
    assert sims[0, 2] < 0.4


@pytest.mark.parametrize("model", [QWEN, MINILM])
def test_no_two_texts_have_a_negative_cosine(model):
    """Searches over the cortex, world and lesson stores keep hits at a 0.0
    floor, so a fake whose unrelated cosines went negative would drop hits
    the real model keeps. Short texts are where hash collisions bite: over
    this vocabulary a signed hash gave hundreds of negative pairs."""
    words = ["".join(p) for p in itertools.product("aeiourstln", repeat=3)][:400]
    vecs = _unit(FakeSentenceTransformer(model), words)
    assert float((vecs @ vecs.T).min()) >= 0.0


def test_the_query_instruction_is_not_content():
    model = FakeSentenceTransformer(QWEN)
    plain, prefixed = _unit(model, ["coffee order", QUERY_PREFIX + "coffee order"])
    assert float(plain @ prefixed) == pytest.approx(1.0)


def test_the_stripped_instruction_is_the_rust_daemons_default():
    """The fake strips the instruction the embedder prepends; that default
    lives in the Rust daemon's config, read here from its source."""
    import re
    from pathlib import Path

    source = (Path(__file__).resolve().parents[1]
              / "rust/daemon/src/config.rs").read_text(encoding="utf-8")
    match = re.search(r'const DEFAULT_QUERY_PREFIX: &str =\s*"((?:\\.|[^"\\])*)";', source)
    assert match, "DEFAULT_QUERY_PREFIX moved; repoint this pin"
    rust_default = match[1].replace("\\n", "\n")
    assert QUERY_PREFIX == rust_default
    assert fake_embedder._QUERY_PREFIX == rust_default


def test_unnormalised_output_is_not_unit_length():
    raw = FakeSentenceTransformer(QWEN).encode(["a longer sentence here"])
    assert abs(float(np.linalg.norm(raw)) - 1.0) > 1e-3


def test_unmarked_tests_get_the_fake_and_the_env_restores_real(monkeypatch):
    monkeypatch.delenv(suite.EMBEDDER_ENV, raising=False)
    monkeypatch.setattr(suite, "_real_model_test", False)
    assert suite._use_fake_embedder((QWEN,), {"device": "cpu"})
    assert not suite._use_fake_embedder((QWEN,), {"backend": "onnx"})
    assert not suite._use_fake_embedder(("some/local-snapshot-path",), {})
    monkeypatch.setenv(suite.EMBEDDER_ENV, "real")
    assert not suite._use_fake_embedder((QWEN,), {"device": "cpu"})


@pytest.mark.parametrize("value, mode", [(None, "fake"), ("fake", "fake"),
                                          ("real", "real")])
def test_the_embedder_mode_reads_the_override(value, mode):
    assert suite.embedder_mode({} if value is None else {suite.EMBEDDER_ENV: value}) == mode


@pytest.mark.parametrize("value", ["Real", "1", "true", ""])
def test_an_unknown_embedder_mode_is_refused(value):
    """A typo must not quietly turn CI's all-real lane into a second fake
    lane that still goes green."""
    with pytest.raises(pytest.UsageError, match=suite.EMBEDDER_ENV):
        suite.embedder_mode({suite.EMBEDDER_ENV: value})


def test_a_real_model_test_gets_the_real_weights(monkeypatch):
    monkeypatch.delenv(suite.EMBEDDER_ENV, raising=False)
    monkeypatch.setattr(suite, "_real_model_test", True)
    assert not suite._use_fake_embedder((QWEN,), {"device": "cpu"})


def test_a_real_model_test_embedding_through_the_fake_fails_loudly(monkeypatch):
    model = FakeSentenceTransformer(QWEN)
    monkeypatch.setattr(suite, "_real_model_test", True)
    with pytest.raises(RuntimeError, match="real_model test is embedding"):
        model.encode(["x"])
