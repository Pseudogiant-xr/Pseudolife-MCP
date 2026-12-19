"""Offline checks for the CPU profile driver."""
import os
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch

import profile_bank as profile


class ProfileTests(unittest.TestCase):
    def test_nearest_rank(self):
        self.assertEqual(profile.summary(list(range(20, 0, -1))),
                         dict(n=20, mean=10.5, low=1, p50=10, p95=19, high=20))

    def test_reject_errors_without_echoing_payload(self):
        for reply in ({"error": "private"}, {"result": {"isError": True}},
                      {"result": {"structuredContent": {"error": "private"}}}):
            with self.assertRaisesRegex(ValueError, "^tool failed$"):
                profile.checked(reply)

    def test_identical_work_at_each_width(self):
        for width in (1, 2, 4, 8):
            work = [i for lane in range(width) for i in profile.indices(24, width, lane)]
            self.assertEqual(sorted(work), list(range(24)))

    def test_failure_codes(self):
        for phase in range(1, 10):
            for fault, exc in enumerate((RuntimeError, TimeoutError, OSError, ValueError,
                                         profile.SchemaMismatch, profile.DaemonExit,
                                         profile.NoPending, profile.ClaimMismatch,
                                         profile.ExtractorFailure, profile.Filtered), 1):
                with self.assertRaises(exc):
                    with profile.step(phase, "dream", self.capture):
                        raise exc("sensitive text 98765")
                self.assertEqual(self.report, (phase, 6, 1, fault))

    def capture(self, *fields):
        self.report = fields

    def test_rejected_store_is_not_a_dream_input(self):
        with self.assertRaises(profile.Filtered):
            profile.store_fixture(lambda args: {"stored": False}, "sample")
        with self.assertRaises(profile.NoPending):
            profile.validate_tick({"pulled": 0}, False)
        with self.assertRaises(profile.ClaimMismatch):
            profile.validate_tick({"pulled": 1, "claims": 0}, True)
        with self.assertRaises(profile.ExtractorFailure):
            profile.validate_tick({"extractor_failed": True}, False)

    def test_tick_outcomes_are_distinct(self):
        for reply, code in [
            ({}, 11), ({"pulled": None}, 11), ({"pulled": 0}, 7),
            ({"pulled": 2}, 12), ({"pulled": True}, 13),
            ({"pulled": 0, "skipped": "dream_in_progress"}, 14),
            ({"hold_phase": "write", "extractor_failed": True}, 15),
            ({"acknowledgement_failed": True, "error": "fixture"}, 16),
            ({"error": "fixture"}, 17), ({"pulled": 1, "events_pass_failed": True}, 18),
        ]:
            with self.subTest(code=code), self.assertRaises(Exception):
                with profile.step(7, "dream", self.capture):
                    profile.validate_tick(reply, False)
            self.assertEqual(self.report, (7, 6, 1, code))

    def test_pull_diagnostics(self):
        for pending, recent, expected in [
            ({}, [], [23]),
            ({"entries": [{"text": "other"}]}, [], [20]),
            ({"entries": []}, [], [19, 21]),
            ({"entries": []}, [{"text": "fixture"}], [19, 22]),
        ]:
            with self.subTest(expected=expected):
                reports = []
                with patch.object(profile, "call", side_effect=[pending, {"entries": recent}]):
                    with self.assertRaises(profile.TickFailure):
                        with profile.step(7, "dream", self.capture):
                            profile.check_pull(None, "fixture", lambda *args: reports.append(args))
                self.assertEqual(reports + [self.report], [(7, 6, 1, n) for n in expected])

    def test_failure_discards_partial_distribution_and_continues(self):
        def tool(client, name, args):
            if name == "store":
                return {"stored": True}
            if name == "search":
                raise TimeoutError()

        with (patch.object(profile, "session"), patch.object(profile, "mark"),
              patch.object(profile, "hook"), patch.object(profile, "call", tool),
              patch.object(profile, "shim_first", return_value=1),
              patch.object(profile.subprocess, "run"), patch.object(profile, "parallel", return_value={}),
              patch.object(profile, "sse_data", return_value=['{"result": {}}'])):
            result = profile.workload(8, "shim", False)
        self.assertEqual(result["failures"], [(7, 2, 1, 2)])
        self.assertNotIn("search", result)
        self.assertNotIn("dream", result)
        self.assertEqual(result["recall"]["n"], 8)
        self.assertIn("search_8", result)

    def test_reaper_consumption_resamples_only_the_lost_tick(self):
        replies = [{"entries": []}, {"entries": [{"text": "lost"}]},
                   {"entries": [{"text": "replacement"}]}, {"pulled": 1, "claims": 1}]
        with patch.object(profile, "call", side_effect=replies), patch.object(profile, "mark"):
            duration, retries = profile.dream_sample(
                None, iter(["lost", "replacement"]).__next__, True, self.fail)
        self.assertGreaterEqual(duration, 0)
        self.assertEqual(retries, 1)

    def test_reaper_retry_bound(self):
        replies = [{"entries": []}, {"entries": [{"text": "fixture"}]}] * 4
        reports = []
        with (patch.object(profile, "call", side_effect=replies), patch.object(profile, "mark"),
              self.assertRaises(profile.TickFailure) as error):
            profile.dream_sample(None, lambda: "fixture", False, lambda *args: reports.append(args))
        self.assertEqual(error.exception.fault, profile.TickFault.INELIGIBLE)
        self.assertEqual(reports, [(7, 6, 1, 19)])

    @unittest.skipUnless(os.name == "posix", "Linux profile driver")
    def test_stalled_shim_is_reaped(self):
        with tempfile.TemporaryDirectory() as folder:
            shim = Path(folder) / "shim"
            for exchange in ("", """read -r init
echo '{"id":1,"result":{}}'
read -r notice
read -r call
echo '{"id":2,"result":{}}'
"""):
                shim.write_text("#!/bin/sh\n" + exchange + "exec sleep 5\n")
                shim.chmod(0o700)
                before = time.monotonic()
                with self.assertRaises(TimeoutError):
                    profile.shim_first(shim, timeout=.2)
                self.assertLess(time.monotonic() - before, 3)
