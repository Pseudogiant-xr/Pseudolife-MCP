"""The committed recall `_mentions` tables must be what their generator
produces today, and the committed golden must cover both outcomes. (The
golden's own generator ran the frozen Python oracle and left with it.)"""
import importlib.util
import json
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


unicode_gen = load("gen_recall_unicode")
GOLDEN = HERE / "goldens" / "recall-mentions.json"


class RecallMentionsGeneration(unittest.TestCase):
    def test_committed_tables_are_current(self):
        self.assertEqual(unicode_gen.TARGET.read_text(encoding="utf-8"), unicode_gen.generated())

    def test_golden_covers_both_outcomes(self):
        rows = json.loads(GOLDEN.read_text(encoding="utf-8"))
        self.assertGreaterEqual(len(rows), 3000)
        self.assertGreater(sum(row[2] for row in rows), 1000)
        self.assertGreater(sum(not row[2] for row in rows), 1000)


if __name__ == "__main__":
    unittest.main()
