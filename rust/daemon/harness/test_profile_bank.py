"""Offline checks for the CPU profile driver."""
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import profile_bank as profile
from profile_lease import checked_step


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
            result = profile.workload(8, "shim", False, io.StringIO())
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
        previous = signal.getsignal(signal.SIGALRM)
        for phase in ("read", "shutdown"):
            with self.subTest(phase=phase):
                # Keep a real child alive, but deliver the alarm at the selected
                # blocking call. The driver's normal deadline is only a backstop.
                child = subprocess.Popen(
                    [sys.executable, "-c", "import signal; signal.pause()"],
                    stdin=subprocess.PIPE, stdout=subprocess.PIPE)
                wait = child.wait
                fired = []

                def interrupt():
                    self.assertIsNone(child.poll())
                    self.assertIsNot(signal.getsignal(signal.SIGALRM), previous)
                    self.assertGreater(signal.getitimer(signal.ITIMER_REAL)[0], 0)
                    fired.append(phase)
                    signal.raise_signal(signal.SIGALRM)

                def shutdown(timeout):
                    if not fired:
                        self.assertTrue(child.stdin.closed)
                        self.assertEqual(child.stdout.readline.call_count, 2)
                        interrupt()
                    return wait(timeout=timeout)

                replies = [b'{"id":1,"result":{}}', b'{"id":2,"result":{}}']
                try:
                    with (patch.object(subprocess, "Popen", return_value=child),
                          patch.object(child.stdout, "readline",
                                       side_effect=interrupt if phase == "read" else replies),
                          patch.object(child, "wait", side_effect=shutdown),
                          self.assertRaises(TimeoutError)):
                        profile.shim_first("shim")
                    self.assertEqual(fired, [phase])
                    self.assertEqual(child.returncode, -signal.SIGKILL)
                    self.assertIs(signal.getsignal(signal.SIGALRM), previous)
                    self.assertEqual(signal.getitimer(signal.ITIMER_REAL), (0, 0))
                finally:
                    signal.setitimer(signal.ITIMER_REAL, 0)
                    signal.signal(signal.SIGALRM, previous)
                    if child.poll() is None:
                        child.kill()
                    wait(timeout=5)
                    child.stdin.close()
                    child.stdout.close()


class LeaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        home = Path(temp.name)
        mocked = patch.object(Path, "home", return_value=home)
        mocked.start()
        self.addCleanup(mocked.stop)
        self.locks = home / ".pseudolife-mcp" / "locks"
        self.locks.mkdir(parents=True)
        self.registration = self.locks / "full-suite.lease"
        self.name = "full-suite@fixture"
        self.env = {"GUEST_LEASE": self.name}

    def assert_checked(self):
        args, env = checked_step(["echo", "two words"], self.env)
        self.assertEqual(args, ["pseudolife-mcp", "lease", "check", self.name,
                                "--", "echo", "two words"])
        self.assertEqual(env["PSEUDOLIFE_SUITE_LOCK_DIR"], str(self.locks.resolve()))
        self.assertEqual(env["PSEUDOLIFE_SUITE_LEASE"], self.name)

    def test_default_guest_registration(self):
        self.registration.write_text(self.name)
        self.assert_checked()

    def test_padded_file_and_environment_override(self):
        self.registration.write_text("  " + self.name + "\n", encoding="utf-8-sig")
        self.assert_checked()
        self.registration.write_text("full-suite@other")
        self.env["PSEUDOLIFE_SUITE_LEASE"] = " " + self.name + " "
        self.assert_checked()

    def test_distinct_general_lease_directory(self):
        self.env["PSEUDOLIFE_LEASE_LOCK_DIR"] = str(self.locks.parent)
        self.registration.write_text(self.name)
        self.assert_checked()

    def test_missing_or_changed_registration_stops_before_command(self):
        with self.assertRaises(SystemExit):
            checked_step(["echo"], self.env)
        self.registration.write_text(self.name)
        self.assert_checked()
        self.registration.write_text("full-suite@other")
        with self.assertRaises(SystemExit):
            checked_step(["echo"], self.env)

class ProfileEvidenceTests(unittest.TestCase):
    def test_engineering_profile_matches_summary(self):
        here = Path(__file__).parent
        doc = (here / "profile-bank.md").read_text(encoding="utf-8")
        data = json.loads((here / "profile-bank.json").read_text())
        main, stages = data["main"], data["stages"]
        eight = stages["search_8"]
        keys = stages["keys_2048"]
        synthetic = data["synthetic"]
        for phrase in (
            f"{main['search_8']['qps']:.3f} searches/s",
            f"{main['search_1']['p95']/1000:.2f} to {main['search_8']['p95']/1000:.2f} seconds",
            f"wait averaged {eight['searchwait']/1000:.2f} seconds",
            f"writer wait was {eight['writewait']:.2f} ms",
            f"{synthetic['idle_kib']:,} KiB idle",
            f"**{synthetic['workload_max_kib']:,} KiB**",
            f"Reranking took {stages['search']['rerank']/data['probe']['search']['mean']:.0%} of mean",
            f"**{main['fresh']['p50'] - main['fact_get']['p50']:.2f} ms** between medians",
            f"**{keys['prefix'] + keys['restore']:.3f} ms** of",
        ):
            self.assertIn(phrase, doc)
        # Reranking dominates search and recall, so the opening must state the
        # setting before any figure, and the synthetic check must repeat it.
        setting = "`memory.reranker.enabled: {}`".format
        conditions = data["conditions"]
        opening = doc.split("searches/s")[0]
        self.assertIn(setting(json.dumps(conditions["reranker_enabled"])), opening)
        self.assertIn(f"the default is `{json.dumps(conditions['reranker_default'])}`", opening)
        memory = doc.split("### Synthetic memory check")[1].split("\n## ")[0]
        self.assertIn(setting(json.dumps(synthetic["reranker_enabled"])), memory)

    def test_raw_samples_are_numeric_and_retain_parallel_iterations(self):
        output = io.StringIO()
        profile.write_samples(output, "search_2", [1.25, 3.5], width=2, lane=1)
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        self.assertEqual(rows, [
            dict(operation=16, width=2, iteration=1, milliseconds=1.25),
            dict(operation=16, width=2, iteration=3, milliseconds=3.5),
        ])
        with self.assertRaises(ValueError):
            profile.write_samples(output, "unregistered", [1.0])
