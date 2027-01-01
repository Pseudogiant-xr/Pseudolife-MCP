"""Offline checks for the CPU profile driver."""
import hashlib
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading
import unittest
import unittest.mock
from unittest.mock import patch

import profile_bank as profile
import profile_seed
import profile_seeded
import profile_start
import profile_trace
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


class SeedTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bank = profile_seed.Bank(now=1.8e9)

    def test_seed_decides_the_bank(self):
        def digest(**kwargs):
            return profile_seed.Bank(**dict(dict(now=1.8e9, scale=.01), **kwargs)).digest()
        self.assertEqual(digest(), digest())
        self.assertNotEqual(digest(), digest(seed=1))
        self.assertNotEqual(digest(), digest(now=1.8e9 + 1))

    def test_every_counted_table_matches_the_committed_size(self):
        committed = json.loads((Path(__file__).parent / "profile-bank.json").read_text())["size"]["bank"]["rows"]
        seeded = {table: len(rows) for table, (_, rows) in self.bank.tables.items()}
        for table, count in committed.items():
            with self.subTest(table=table):
                if type(count) is int and count:
                    self.assertEqual(seeded[table], count)
                elif table in seeded:
                    self.assertLess(seeded[table], 100)
                else:
                    self.assertIn(table, profile_seed.unseeded())

    def test_no_seeded_session_or_entry_leaves_work_for_the_reaper(self):
        def column(table, name):
            columns, rows = self.bank.tables[table]
            return [row[columns.index(name)] for row in rows]
        for table in ("episodes", "client_sessions"):
            self.assertNotIn(None, column(table, "ended_at"))
        self.assertLess(max(column("episodes", "ended_at")), 1.8e9)
        self.assertEqual(set(column("entries", "dream_state")), {"acknowledged"})

    def test_new_questions_are_never_repeated(self):
        groups = [profile_seed.new_queries(40, group) for group in (
            "recall", "search_1", "search_2", "search_4", "search_8")]
        self.assertEqual(len({text for group in groups for text in group}), 200)
        self.assertEqual(groups[0], profile_seed.new_queries(40, "recall"))
        self.assertFalse(set(groups[0]) & set(profile.QUERIES))
        named = [text.partition(" for the ")[2] for group in groups for text in group if " for the " in text]
        self.assertEqual(len(named), 100)
        self.assertLessEqual(set(named), set(self.bank.names))

    def test_the_number_of_calls_and_the_seed_are_fixed(self):
        needed = ["run", "--models", "m", "--runtime", "r", "--rerankers", "off"]
        with (patch.object(profile_seeded, "run") as run, patch("sys.stderr", io.StringIO()),
              patch.object(signal, "signal"), patch.object(signal, "SIGHUP", 1, create=True)):
            for extra, calls in ([], 40), (["--quick"], 8):
                profile_seeded.main(needed + extra)
                self.assertEqual(run.call_args.args[0].runs, calls)
            run.reset_mock()
            for extra in (["--runs", "160"], ["--seed", "1"]):
                with self.assertRaises(SystemExit):
                    profile_seeded.main(needed + extra)
            run.assert_not_called()

    def test_copy_escapes_text(self):
        row = ("a\tb\n\\c", None, True, 1.5, {"k": 1}, profile_seed.Vector(["one", "two"]))
        self.assertEqual(profile_seed.copy_line(row, lambda parts: str(len(parts))),
                         r'a\tb\n\\c' + "\t\\N\tt\t1.5\t" + '{"k": 1}' + "\t2\n")

    def test_every_vector_is_a_unit_mean_of_embedded_parts(self):
        parts = {part for _, rows in self.bank.tables.values() for row in rows for value in row
                 if type(value) is profile_seed.Vector for part in value.parts}
        self.assertLessEqual(parts, set(profile_seed.vector_parts()))
        self.assertEqual(profile_seeded.vector_text([[1.0, 0.0], [5.0, 8.0]]), "[0.6,0.8]")


class SeededRunTests(unittest.TestCase):
    ROWS = {"entries": 7000, "episodes": 1100, "dream_runs": 50, "memory_traces": 14000,
            "coordination_events": 150000}

    def test_a_run_without_a_reranker_setting_is_refused(self):
        needed = ["run", "--models", "m", "--runtime", "r"]
        with (patch.object(profile_seeded, "run") as run, patch("sys.stderr", io.StringIO()) as errors,
              patch.object(signal, "signal"), patch.object(signal, "SIGHUP", 1, create=True)):
            for extra in ([], ["--rerankers", "on,maybe"]):
                with self.assertRaises(SystemExit):
                    profile_seeded.main(needed + extra)
            run.assert_not_called()
            self.assertIn("--rerankers", errors.getvalue())
            profile_seeded.main(needed + ["--rerankers", "off,on"])
            self.assertEqual(run.call_args.args[0].rerankers, ["off", "on"])
        start = subprocess.run([sys.executable, profile_start.__file__, "--bin", "b", "--models", "m",
                                "--runtime", "r", "--mode", "main"], capture_output=True, text=True)
        self.assertEqual(start.returncode, 2)
        self.assertIn("--reranker", start.stderr)

    def test_configuration_differs_only_in_the_requested_reranker(self):
        written = {}
        for setting in ("on", "off"):
            with tempfile.TemporaryDirectory() as home:
                env = profile_start.environment(Path(home), Path("m"), Path("r"), setting)
                written[setting] = json.loads((Path(home) / "data/config.yaml").read_text())
                self.assertEqual(env["PSEUDOLIFE_DAEMON_RERANK_DIR"], str(Path("m") / "reranker"))
        self.assertIs(written["on"]["memory"].pop("reranker")["enabled"], True)
        self.assertIs(written["off"]["memory"].pop("reranker")["enabled"], False)
        self.assertEqual(written["on"], written["off"])

    def test_plan_mirrors_the_settings_and_times_clean_builds_first(self):
        cells = profile_seeded.plan(["off", "on", "on", "off"], Path("probe"))
        self.assertEqual([c["reranker"] for c in cells[:4]], ["off", "on", "on", "off"])
        for setting in ("off", "on"):
            self.assertEqual({c["bank"] for c in cells if c["mode"] == "hook" and c["reranker"] == setting
                              and not c["stages"]}, set(profile_seeded.BANKS))
        late = [c["stages"] or c["mode"] == "trace" for c in cells]
        self.assertEqual(late, sorted(late))
        self.assertEqual(len({c["name"] for c in cells}), len(cells))

    def check(self, cell=None, before=None, after=None, result=None, log=""):
        cell = dict(dict(mode="serving", bank="seeded"), **(cell or {}))
        before = dict(self.ROWS, **(before or {}))
        return profile_seeded.problems(cell, before, dict(before, **(after or {})), result or {}, log, self.ROWS)

    def test_a_cell_with_a_shrunken_or_wrong_bank_is_not_valid(self):
        self.assertEqual(self.check(), [])
        self.assertEqual(self.check(before={"coordination_events": 150001}), [])
        self.assertTrue(self.check(before={"entries": 500}))
        self.assertTrue(self.check(after={"coordination_events": 3}))
        self.assertTrue(self.check(after={"entries": 6999}))
        self.assertEqual(self.check(after={"entries": 6999}, log="capacity eviction true drop: entry_id=1"), [])
        evicted = "capacity eviction true drop: entry_id=1"
        self.assertTrue(self.check(after={"memory_traces": 13985}))
        self.assertEqual(self.check(after={"memory_traces": 13985}, log=evicted), [])
        self.assertTrue(self.check(after={"memory_traces": 13000}, log=evicted))
        self.assertTrue(self.check(cell={"bank": "no-board"}))
        self.assertEqual(self.check(cell={"bank": "no-board"}, before={"coordination_events": 0}), [])

    def test_background_work_and_empty_replies_are_not_valid(self):
        self.assertTrue(self.check(after={"dream_runs": 51}))
        self.assertTrue(self.check(log="session reaper: idle sessions closed or swept"))
        for line in ("Cross-encoder reranker failed to load (x) — disabling reranking",
                     "episode write-through failed: x", "reference pool skipped: x"):
            self.assertTrue(self.check(log=f"ready\n{line}\n"), line)
        self.assertEqual(self.check(log='{"text": "the step failed"}\nPROFILE search\n'), [])
        self.assertTrue(self.check(result={"failures": [[7, 2, 1, 2]]}))
        for key, reply in (("search", {"served": [7, 8, 9]}), ("recall_new", {"seeds": [0, 2, 4], "edges": [0, 1, 3]}),
                           ("recall", {"seeds": [2, 3, 4], "edges": [0, 0, 0]}), ("hook", {"bytes": [10, 90, 5000]})):
            self.assertTrue(self.check(result={key: {"reply": reply}}), key)
        self.assertEqual(self.check(result={"recall": {"reply": {"seeds": [2, 3, 4], "edges": [0, .1, 3]}},
                                            "search_8": {"reply": {"served": [8, 8, 9]}}}), [])
        self.assertEqual(profile.spread([{"edges": 0}, {"edges": 3}]), {"edges": [0, 1.5, 3]})
        self.assertEqual(profile.shape("recall", {"seeds": ["a"], "truncated": True}),
                         dict(seeds=1, entities=0, edges=0, texts=0, cut=1))

    LOG = ("TIMER pg 5000000\nPROFILE search\nTIMER pg 1000000\nTIMER pg 3000000\nother\n"
           "PROFILE end\nTIMER pg 9000000\nPROFILE search\nTIMER embed 2000000\nPROFILE end\n")

    def test_stage_means_use_only_timers_between_the_markers(self):
        rows = profile_seeded.stage_rows(self.LOG)
        self.assertEqual(rows, [dict(operation=2, block=1, timer=12, count=2, nanoseconds=4000000),
                                dict(operation=2, block=3, timer=1, count=1, nanoseconds=2000000)])
        self.assertEqual(profile_seeded.stage_means(rows, {"failures": [[7, 2, 1, 2]]}), {})
        self.assertEqual(profile_seeded.stage_means(rows, {"search": {"n": 2}}),
                         {"search": {"embed": {"ms": 1.0, "count": .5}, "pg": {"ms": 2.0, "count": 1.0}}})

    def test_statements_the_idle_daemon_sends_too_stay_unresolved(self):
        def sent(*calls):
            return {"tables": [], "statements": [dict(query=query, calls=count) for query, count in calls]}
        for calls in (2, 8, 80):
            trace = profile_trace.attribute({
                "idle": sent(("SELECT token FROM principals", 3)),
                "hook": sent(("SELECT token FROM principals", calls), ("INSERT INTO episodes (id) VALUES ($1)", 1)),
            }, ["principals", "episodes", "facts"])
            self.assertEqual(trace["hook"]["own_tables"], ["episodes"])
            self.assertEqual(trace["hook"]["unresolved_tables"], ["principals"])

    def test_a_session_start_without_registration_is_a_failure(self):
        response = unittest.mock.Mock(status=200)
        with patch.object(profile.http.client, "HTTPConnection") as connection, patch.dict(
                os.environ, PSEUDOLIFE_MCP_TOKEN="t"):
            connection.return_value.getresponse.return_value = response
            response.read.return_value = b"policy " * 300
            with self.assertRaises(ValueError):
                profile.hook(1)
            response.read.return_value += "Session episode: abc — pass".encode()
            self.assertGreater(profile.hook(1)["bytes"], 1000)

    def test_a_measurement_holds_the_suite_lock_until_cleanup_ends(self):
        order = []
        busy = profile_seeded.suite_lock.SuiteLockBusy
        with (patch.object(profile_seeded.suite_lock, "acquire", side_effect=lambda *_, **__: order.append("lock")) as lock,
              patch.object(profile_seeded.suite_lock, "release", side_effect=lambda *_, **__: order.append("release")),
              patch.object(profile_seeded, "profile", side_effect=lambda _: order.append("profile")) as work):
            profile_seeded.run(unittest.mock.Mock(quick=False))
            self.assertEqual(order, ["lock", "profile", "release"])
            self.assertEqual(lock.call_args.args[1], "fail")
            work.side_effect = KeyboardInterrupt
            with self.assertRaises(KeyboardInterrupt):
                profile_seeded.run(unittest.mock.Mock(quick=False))
            self.assertEqual(order[-1], "release")
            work.reset_mock()
            lock.side_effect = busy("held")
            with self.assertRaisesRegex(SystemExit, "suite is running"):
                profile_seeded.run(unittest.mock.Mock(quick=False))
            work.assert_not_called()

    def test_a_measurement_needs_a_machine_with_one_suite_slot(self):
        slots = profile_seeded.suite_lock.SLOTS_ENV
        with tempfile.TemporaryDirectory() as directory:
            file = Path(directory) / profile_seeded.suite_lock.SLOTS_FILE
            for in_file, in_shell, allowed in ((None, None, True), ("1", None, True), ("1", "1", True),
                                               ("2", None, False), (None, "2", False), ("2", "1", False),
                                               ("many", None, False)):
                with self.subTest(file=in_file, shell=in_shell):
                    file.unlink(missing_ok=True)
                    if in_file:
                        file.write_text(in_file)
                    shell = {profile_seeded.suite_lock.LOCK_DIR_ENV: directory}
                    if in_shell:
                        shell[slots] = in_shell
                    with (patch.dict(os.environ, shell), patch.object(profile_seeded.suite_lock, "acquire") as lock,
                          patch.object(profile_seeded.suite_lock, "release"),
                          patch.object(profile_seeded, "profile") as work):
                        if not in_shell:
                            os.environ.pop(slots, None)
                        if allowed:
                            profile_seeded.run(unittest.mock.Mock(quick=False))
                        else:
                            with self.assertRaisesRegex(SystemExit, "full-suite.slots"):
                                profile_seeded.run(unittest.mock.Mock(quick=False))
                        self.assertEqual((lock.called, work.called), (allowed, allowed))

    def test_a_failed_cell_is_recorded_with_its_reason(self):
        real = profile_seeded.run_cell

        def failing(command, cwd, stdout, stderr):
            stderr.write(b"Traceback\nValueError: hook failed\n")
            return unittest.mock.Mock(**{"wait.return_value": 1})

        def run_cell(cell, args, server, root, binaries):
            if cell["mode"] != "hook":
                (root / cell["name"]).mkdir()
                return {}, ""
            with (patch.object(profile_seeded, "cell_command", return_value=[]),
                  patch.object(profile_seeded.subprocess, "Popen", side_effect=failing)):
                return real(cell, args, server, root, binaries)
        seeded = profile_seed.Bank(scale=profile_seeded.QUICK_SCALE).tables
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in profile_seeded.BINARIES:
                (root / name).write_bytes(b"x")
            args = unittest.mock.Mock(quick=True, results=root, bin=root, probe_bin=None, runs=8, rerankers=["off"])
            server = unittest.mock.Mock()
            server.name = "container-name"
            server.sql.return_value = "1"
            server.commit_ms.return_value = 1.0
            counts = {table: len(rows) for table, (_, rows) in seeded.items()}
            # The first look is the manifest's. Then each cell is counted before and after it.
            empty = dict.fromkeys(counts, 0)
            server.counts.side_effect = [counts, counts, counts, empty, empty, counts]
            with (patch.object(profile_seeded, "Postgres", return_value=server),
                  patch.object(profile_seeded, "Vectors", return_value=unittest.mock.Mock(identity="m")),
                  patch.object(profile_seeded, "run_cell", run_cell), patch.object(signal, "signal"),
                  patch.object(signal, "SIGHUP", 1, create=True), patch.object(
                      profile_seeded, "DISK_FLOOR", 0), patch("sys.stdout", io.StringIO()) as printed,
                  patch.object(profile_seeded, "plan", return_value=[
                      dict(name=f"0{i}", mode=mode, reranker="off", bank="seeded", stages=False)
                      for i, mode in enumerate(("serving", "serving", "hook", "trace"), 1)]),
                  self.assertRaisesRegex(SystemExit, "hook failed")):
                profile_seeded.profile(args)
            server.remove.assert_called_once_with()
            self.assertIn("container-name", printed.getvalue())
            manifest = json.loads(next(root.glob("quick-*/manifest.json")).read_text())
            self.assertEqual(manifest["cells"][0]["problems"], [])
            wrong = {problem.split()[0] for problem in manifest["cells"][1]["problems"]}
            self.assertEqual(wrong, set(seeded))
            self.assertIn("ValueError: hook failed", manifest["cells"][-1]["problems"][0])
            self.assertLess(len(manifest["cells"]), len(manifest["planned"]))

    def test_an_unconfirmed_removal_names_the_container(self):
        server = profile_seeded.Postgres()
        for replies, warned in ((["abc", "", ""], False), (["", ""], False), (["abc", "", "abc"], True),
                                (OSError(), True)):
            with (patch.object(server, "docker", side_effect=replies) as docker,
                  patch("sys.stderr", io.StringIO()) as errors):
                server.remove()
            self.assertEqual(server.name in errors.getvalue(), warned)
            removed = [call.args for call in docker.call_args_list if call.args[0] == "rm"]
            self.assertEqual(removed, [("rm", "-fv", server.name)] if replies in (["abc", "", ""], ["abc", "", "abc"])
                             else [])

    @unittest.skipUnless(os.name == "posix", "Linux profile driver")
    def test_a_stop_during_the_container_start_waits_for_its_id(self):
        server = profile_seeded.Postgres()

        def create():
            # start() masks this thread. A process-wide signal can reach an
            # unrelated worker thread before the fake container has an ID.
            signal.pthread_kill(threading.get_ident(), signal.SIGTERM)
            server.id = "abc"

        def stop(*_):
            raise SystemExit(server.id)
        previous = signal.signal(signal.SIGTERM, stop)
        try:
            with patch.object(server, "create", side_effect=create), self.assertRaises(SystemExit) as stopped:
                server.start()
        finally:
            signal.signal(signal.SIGTERM, previous)
        self.assertEqual(stopped.exception.code, "abc")

    @unittest.skipUnless(sys.platform == "linux", "Linux profile driver")
    def test_a_stop_signals_only_the_recorded_process(self):
        child = subprocess.Popen(["sleep", "600"])
        self.addCleanup(child.wait)
        self.addCleanup(child.kill)
        parent = unittest.mock.Mock(**{"wait.side_effect": subprocess.TimeoutExpired("sudo", 0)})
        with tempfile.TemporaryDirectory() as directory, patch.object(os, "kill", wraps=os.kill) as sent:
            record = Path(directory) / "driver.pid"
            pid, began = profile_start.identity(child.pid).split()
            self.assertEqual(int(pid), child.pid)
            # The same PID with another start time is another process. The rest is a driver that never started.
            for text in (f"{pid} {int(began) - 1}", pid, "", None):
                record.unlink(missing_ok=True)
                if text is not None:
                    record.write_text(text)
                profile_seeded.stop_driver(parent, record)
                sent.assert_not_called()
            record.write_text(profile_start.identity(child.pid))
            profile_seeded.stop_driver(child, record)
        self.assertEqual(child.returncode, -signal.SIGTERM)

    @unittest.skipUnless(os.name == "posix", "Linux profile driver")
    def test_a_stop_does_not_wait_for_calls_in_flight(self):
        script = """
import subprocess, sys, signal, threading, time
from concurrent.futures import ThreadPoolExecutor
import profile_start
child = subprocess.Popen(["sleep", "600"])
profile_start.CHILDREN.append(child)
signal.signal(signal.SIGTERM, profile_start.stop_now)
with ThreadPoolExecutor(1) as pool:
    call = pool.submit(time.sleep, 600)
    print(child.pid, flush=True)
    call.result()
"""
        driver = subprocess.Popen([sys.executable, "-c", script], cwd=Path(__file__).parent,
                                  stdout=subprocess.PIPE, text=True)
        self.addCleanup(driver.stdout.close)
        self.addCleanup(driver.kill)
        child = int(driver.stdout.readline())
        driver.terminate()
        self.assertEqual(driver.wait(timeout=120), 128 + signal.SIGTERM)
        with self.assertRaises(ProcessLookupError):
            os.kill(child, 0)

    def summarize(self, root, out="out.json", **changes):
        cell = dict(name="01", mode="serving", reranker="off", bank="seeded", stages=False, problems=[],
                    result={"search": {"n": 2}})
        (root / "01").mkdir(exist_ok=True)
        (root / "01/daemon.log").write_text(self.LOG)
        with open(root / "01/samples.jsonl", "w") as output:
            profile.write_samples(output, "search", [1.0, 3.0])
        manifest = dict(quick=False, dirty=False, planned=["01"], cells=[dict(cell, **changes.pop("cell", {}))])
        (root / "manifest.json").write_text(json.dumps(dict(manifest, **changes)))
        with patch("sys.stdout", io.StringIO()):
            profile_seeded.main(["summarize", str(root), "--machine", "Linux dev box",
                                 "--out", str(root / out), "--board-lease-confirmed"])
        return json.loads((root / out).read_text())

    def test_only_a_complete_measurement_can_be_summarized(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for changes in ({"quick": True}, {"dirty": True}, {"cell": {"problems": ["x"]}},
                            {"planned": ["01", "02"]}):
                with self.assertRaises(SystemExit):
                    self.summarize(root, **changes)
                self.assertFalse((root / "out.json").exists())
            with patch("sys.stderr", io.StringIO()) as errors, self.assertRaises(SystemExit):
                profile_seeded.main(["summarize", str(root), "--machine", "m", "--out", str(root / "out.json")])
            self.assertIn("--board-lease-confirmed", errors.getvalue())
            result = self.summarize(root)
            self.assertIn("confirmed", result["board_lease"])
            raw = (root / f"eval-rows-{result['raw_rows_sha256']}.jsonl").read_bytes()
            self.assertEqual(hashlib.sha256(raw).hexdigest(), result["raw_rows_sha256"])
            self.assertEqual(result["pooled"]["off"]["search"]["mean"], 2)
            written = (root / "out.json").read_bytes()
            with self.assertRaisesRegex(SystemExit, "exists already"):
                self.summarize(root, cell={"stages": True})
            self.assertEqual((root / "out.json").read_bytes(), written)
            self.assertEqual(len(list(root.glob("eval-rows-*"))), 1)
            result = self.summarize(root, "second.json", cell={"stages": True})
            raw = (root / f"eval-rows-{result['raw_rows_sha256']}.jsonl").read_text().splitlines()
            self.assertEqual([json.loads(row).get("nanoseconds") for row in raw], [None, None, 4000000, 2000000])
            self.assertEqual(result["cells"][0]["stage"]["search"]["pg"], {"ms": 2.0, "count": 1.0})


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
            # The older column of the later comparison.
            f"| Search p50 (ms) | {main['search']['p50']:,.0f} |",
            f"| Searches/s, one client | {main['search_1']['qps']:.2f} |",
            f"| p95 with eight clients (ms) | {main['search_8']['p95']:,.0f} |",
            f"| Mean reranker time in a search (ms) | {stages['search']['rerank']:,.0f} |",
            f"| Recall p50, p95 (ms) | {main['recall']['p50']:,.0f}, {main['recall']['p95']:,.0f} |",
            f"| Session start p50 (ms) | {main['hook']['p50']:.0f} |",
            f"| Store p50 (ms) | {main['store']['p50']:.0f} |",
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
