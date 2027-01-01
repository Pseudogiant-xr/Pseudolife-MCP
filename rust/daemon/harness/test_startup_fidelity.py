"""Keep serialization fixtures independent of unspecified top-k ties."""
from __future__ import annotations

import unittest

import numpy as np

from startup_fixture import entry_rows


def normalize(vectors, axis):
    """torch.nn.functional.normalize in float32: v / max(||v||, 1e-12)."""
    norms = np.linalg.norm(vectors, axis=axis, keepdims=True)
    return vectors / np.maximum(norms, np.float32(1e-12))


class SurpriseFixtureTests(unittest.TestCase):
    def test_surprise_fixture_has_strictly_descending_dense_scores(self):
        rows = entry_rows("surprise-real-text-rounding")
        matrix = np.array([row["embedding"] for row in rows], dtype=np.float32)
        query = np.zeros(matrix.shape[1], dtype=np.float32)
        query[0] = 1.0
        scores = (normalize(matrix, 1) @ query).tolist()
        self.assertTrue(all(left > right for left, right in zip(scores, scores[1:])), scores)
        self.assertEqual([round(score, 4) for score in scores], [1.0, 0.8, 0.6, 0.0])
        self.assertEqual([round(row["surprise"], 4) for row in rows],
                         [0.5, 0.0001, 0.1232, 0.875])


if __name__ == "__main__":
    unittest.main()
