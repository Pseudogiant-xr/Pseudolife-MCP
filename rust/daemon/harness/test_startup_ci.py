"""Startup CI's writer guard runs offline against a stubbed admin connection."""
import contextlib
import importlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2]))
sys.path.insert(0, str(HERE))
import database_tests
import silent_tests
import startup_ci


class Connection:
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def execute(self, *args):
        pass


def fake_run(command, *, env, **kwargs):
    if "PL_BANK_IDENTITY_TEST_DSN" in env:
        assert command[1:3] == ["--ignored", "--exact"]
        assert command[3] in startup_ci.BANK_IDENTITY_CHECKS
        return subprocess.CompletedProcess(command, 0, "test result: ok. 1 passed; 0 failed\n", "")
    if "PL_SHADOW_REFRESH_DSN" in env:
        assert env["PL_SHADOW_REFRESH_REQUIRED"] == "1"
        assert all(f in command for f in startup_ci.SHADOW_DB_FILTERS)
        return subprocess.CompletedProcess(
            command, 0, f"test result: ok. {startup_ci.SHADOW_DB_TESTS} passed; 0 failed\n", "")
    if "PL_PGS_MUTATION_DSN" in env:
        return subprocess.CompletedProcess(command, 0, "1 passed\n", "")
    if env.get("PSEUDOLIFE_DAEMON_MUTANT") == "startup-skip-writer-guard":
        return subprocess.CompletedProcess(
            command, 101, "1 failed\n",
            'seating inherited the abandoned transaction: [("retired", 1)]\n')
    return subprocess.CompletedProcess(command, 0, "1 passed\n", "")


FIXTURE = {"PL_SHADOW_EMBED_FIXTURE": "model", "ORT_DYLIB_PATH": "runtime"}


class Disposable:
    """The two pgdisposable calls the shadow step makes, recorded."""
    PREFIX = "pl_cf_pgs_"

    def __init__(self):
        self.created, self.dropped = [], []

    def name(self, label):
        return label

    def create(self, name):
        self.created.append(name)
        return "postgresql://disposable/" + name

    def drop(self, name):
        self.dropped.append(name)


class ShadowRefresh(unittest.TestCase):
    """The shadow step fails unless every database test ran and passed."""

    def run_step(self, outcome):
        pg = Disposable()
        with patch.object(startup_ci.subprocess, "run", side_effect=outcome), \
                patch.object(startup_ci, "shadow_fixture", return_value=FIXTURE):
            result = startup_ci.shadow_refresh(Path("daemon-test"), {}, pg)
        self.assertEqual(pg.created, pg.dropped)
        return result

    def test_all_required_tests_passing_is_accepted(self):
        result = self.run_step(lambda command, **kw: subprocess.CompletedProcess(
            command, 0, f"test result: ok. {startup_ci.SHADOW_DB_TESTS} passed; 0 failed\n", ""))
        self.assertTrue(result["accepted"], result)

    def test_fewer_passes_fail(self):
        result = self.run_step(lambda command, **kw: subprocess.CompletedProcess(
            command, 0, f"test result: ok. {startup_ci.SHADOW_DB_TESTS - 1} passed; 0 failed\n", ""))
        self.assertFalse(result["accepted"], result)

    def test_more_passes_fail(self):
        result = self.run_step(lambda command, **kw: subprocess.CompletedProcess(
            command, 0, f"test result: ok. {startup_ci.SHADOW_DB_TESTS + 1} passed; 0 failed\n", ""))
        self.assertFalse(result["accepted"], result)

    def test_a_nonzero_exit_fails(self):
        result = self.run_step(lambda command, **kw: subprocess.CompletedProcess(
            command, 101, f"test result: ok. {startup_ci.SHADOW_DB_TESTS} passed; 0 failed\n", ""))
        self.assertFalse(result["accepted"], result)

    def test_a_timeout_fails(self):
        def expire(command, **kw):
            raise subprocess.TimeoutExpired(command, kw["timeout"], output="partial\n")
        result = self.run_step(expire)
        self.assertEqual(result, {"exit_code": None, "timed_out": True, "accepted": False})


class WriterGuard(unittest.TestCase):
    def test_every_database_it_creates_is_owned_through_hydration(self):
        for platform, identity_checks in (("linux", startup_ci.BANK_IDENTITY_CHECKS), ("win32", ())):
            with self.subTest(platform=platform):
                self.check_database_creation(platform, identity_checks)

    def check_database_creation(self, platform, identity_checks):
        saved = sys.modules.pop("pgdisposable", None)
        try:
            with patch.dict(os.environ, {"PL_HARNESS_SLICE": "pgs"}):
                pg = importlib.import_module("pgdisposable")
                created = []
                with patch.object(pg, "_admin", Connection), \
                        patch.object(pg, "_login", return_value=("user", "secret")), \
                        patch.object(pg, "assert_disposable_database"), \
                        patch.object(pg, "create_from_default_template",
                                     side_effect=lambda conn, statement: created.append(statement)), \
                        patch.object(startup_ci.subprocess, "run", side_effect=fake_run), \
                        patch.object(startup_ci, "shadow_fixture", return_value=FIXTURE), \
                        patch.object(startup_ci, "PLATFORM", platform), \
                        patch.object(database_tests, "run_all",
                                     return_value={"bank_tests": {"accepted": True}}) as run_all, \
                        tempfile.TemporaryDirectory() as tmp:
                    output = Path(tmp) / "startup.json"
                    code = startup_ci.writer_guard(Path("daemon-test"), Path("client-test"), {}, output)
                    result = json.loads(output.read_text(encoding="utf-8"))
        finally:
            sys.modules.pop("pgdisposable", None)
            if saved is not None:
                sys.modules["pgdisposable"] = saved
        self.assertEqual(code, 0)
        linux = platform == "linux"
        self.assertEqual(set(result), {"control", "hydration_rows", "mutant", "shadow_refresh",
                                      *identity_checks, *(["bank_tests"] if linux else [])})
        self.assertEqual([call.args[:2] for call in run_all.call_args_list],
                         [(Path("daemon-test"), Path("client-test"))] if linux else [])
        self.assertTrue(all(value["accepted"] for value in result.values()), result)
        self.assertEqual(len(created), 4 + len(identity_checks))


def libtest(*passed, failed=(), code=0):
    """A libtest run as subprocess.run returns it."""
    lines = [f"test {name} ... ok" for name in passed] + [f"test {name} ... FAILED" for name in failed]
    status = "FAILED" if failed else "ok"
    return subprocess.CompletedProcess([], code, "\n".join(
        [*lines, "", f"test result: {status}. {len(passed)} passed; {len(failed)} failed; 0 ignored; "
                     "0 measured; 9 filtered out; finished in 0.10s", ""]), "")


class DatabaseTests(unittest.TestCase):
    """The 42 database tests (#2504): a group passes only when exactly the
    tests it names ran and passed."""

    def run_tests(self, outcome, tests=("a::one", "a::two")):
        with patch.object(database_tests.subprocess, "run", side_effect=[outcome]) as run, \
                patch("sys.stdout"), patch("sys.stderr"):
            result = database_tests.run_tests(Path("bin"), tests, {"PSEUDOLIFE_DAEMON_MUTANT": "x"},
                                              "PL_W1A_TEST_DSN", "dsn")
        return result, run.call_args

    def test_exactly_the_named_tests_passing_is_accepted(self):
        result, call = self.run_tests(libtest("a::one", "a::two"))
        self.assertTrue(result["accepted"], result)
        self.assertEqual(call.args[0], ["bin", "--include-ignored", "--exact", "a::one", "a::two",
                                        "--test-threads=1"])
        self.assertEqual(call.kwargs["env"], {"PL_W1A_TEST_DSN": "dsn"})

    def test_anything_else_is_refused(self):
        hung = subprocess.TimeoutExpired([], 1, output=b"test a::one ... ok\n")
        for name, outcome in {
            "fewer": libtest("a::one"), "none": libtest(),
            "more": libtest("a::one", "a::two", "a::three"), "another": libtest("a::one", "a::three"),
            "failed": libtest("a::one", failed=["a::two"], code=101),
            "nonzero exit": libtest("a::one", "a::two", code=1),
            "no summary": subprocess.CompletedProcess([], 0, "test a::one ... ok\ntest a::two ... ok\n", ""),
            "hung": hung,
        }.items():
            with self.subTest(name):
                self.assertFalse(self.run_tests(outcome)[0]["accepted"])

    def test_the_groups_hold_the_42_tests_once_each(self):
        tests = [*database_tests.DAEMON_TESTS, *database_tests.CLIENT_TESTS]
        self.assertEqual(len(tests), 42)
        self.assertEqual(len(set(tests)), 42)

    def run_all(self, **broken):
        seen = []

        def run_tests(binary, tests, env, variable, dsn):
            seen.append((str(binary), tests, variable, dsn))
            return {"accepted": True}

        @contextlib.contextmanager
        def bank(pg, slice_id):
            yield slice_id

        @contextlib.contextmanager
        def role_bank():
            yield "roles"

        fakes = {"run_tests": run_tests, "bank": bank, "role_bank": role_bank,
                 "writer_session": lambda binary, env: {"accepted": True}, **broken}
        with patch.multiple(database_tests, **fakes), patch("sys.stderr"):
            return database_tests.run_all(Path("daemon"), Path("client"), {}, None), seen

    def test_every_group_runs_on_the_bank_it_needs(self):
        result, seen = self.run_all()
        self.assertEqual(seen, [
            ("daemon", (database_tests.CREATE_BANK,), "PL_W1A_OPEN_DSN", "w1a"),
            ("daemon", database_tests.BANK_TESTS, "PL_W1A_TEST_DSN", "w1a"),
            ("client", database_tests.CLIENT_TESTS, "PL_W1A_TEST_DSN", "w1a"),
            ("daemon", database_tests.ROLE_TESTS, "PL_W1A_TEST_DSN", "roles"),
            ("daemon", database_tests.EMPTY_TESTS, "PL_W1A_EMPTY_DSN", "w1a"),
            ("daemon", database_tests.TRACE_TESTS, "PL_W2D_GUARD_DSN", "w2d")])
        self.assertIn("writer_tests", result)
        self.assertTrue(all(value["accepted"] for value in result.values()))

    def test_a_group_that_cannot_start_fails_and_the_others_still_run(self):
        def no_server():
            raise RuntimeError("no server")
        result, seen = self.run_all(role_bank=no_server)
        self.assertEqual(result["role_tests"], {"error": "RuntimeError", "accepted": False})
        self.assertEqual([name for name, value in result.items() if not value["accepted"]], ["role_tests"])
        self.assertEqual(seen[-1][2], "PL_W2D_GUARD_DSN")


class SilentTests(unittest.TestCase):
    """No Rust test passes, or stays ignored, for want of something CI never
    gives it (silent_tests.py)."""

    @classmethod
    def setUpClass(cls):
        cls.found = silent_tests.scan(silent_tests.crates())

    def test_every_test_that_needs_something_is_in_a_selection(self):
        missing = silent_tests.unselected(self.found)
        self.assertFalse(missing, "no harness runs these, so they can pass or sit ignored without testing "
                                  "anything; add each to a selection (database_tests.py for a database test):\n"
                         + "\n".join(f"{name}: {why}" for name, why in missing.items()))

    def test_the_scan_sees_every_selected_test_as_ignored_and_reading_its_bank(self):
        tests = {*(f"daemon {name}" for name in database_tests.DAEMON_TESTS),
                 *(f"client {name}" for name in database_tests.CLIENT_TESTS)}
        for name in tests:
            self.assertRegex(self.found.get(name, "missing"), r"^reads PL_\w+_DSN$", name)
        ignored = {f"{crate.name} {'::'.join((*crate.module(path), *test.module, test.name))}"
                   for crate in silent_tests.crates() for path, text in crate.files.items()
                   for test in silent_tests.functions(text)
                   if test.is_test and silent_tests.IGNORE.search(test.attributes)}
        self.assertFalse(tests - ignored)

    def test_every_accepted_or_driven_test_is_still_there(self):
        self.assertFalse(set(silent_tests.KNOWN) - set(self.found), "remove these from KNOWN")
        for name, script in silent_tests.DRIVEN.items():
            self.assertIn(f"daemon {name}", self.found)
            self.assertIn(f'"{name}"', (HERE / script).read_text(encoding="utf-8"), script)

    def suspects(self, body, attributes="", extra=""):
        source = f"mod tests {{\n{extra}    #[tokio::test]\n{attributes}    async fn it() {{\n{body}    }}\n}}\n"
        return silent_tests.suspects(source, {"CHILD_ROOT"}).get(("tests", "it"))

    def test_it_names_each_way_a_test_can_be_silent(self):
        helper = ('    fn dsn() -> String {\n        std::env::var("PL_NEW_DSN").unwrap()\n    }\n\n'
                  "    async fn bank() -> Client {\n        connect(&dsn()).await\n    }\n\n")
        for name, arguments, why in (
            ("reads", ('        let dsn = std::env::var("PL_NEW_DSN").unwrap();\n',), "reads PL_NEW_DSN"),
            ("helper", ("        let c = bank().await;\n", "", helper), "reads PL_NEW_DSN"),
            ("ignored", ("        run();\n", '    #[ignore = "needs a database"]\n'),
             "is ignored: needs a database"),
            ("let else", ("        let Some(tool) = find_tool() else {\n            return;\n        };\n",),
             "returns early at `let Some(tool) = find_tool() else {`"),
            ("one line", ("        let Some(tool) = find_tool() else { return };\n",),
             "returns early at `let Some(tool) = find_tool() else { return };`"),
            ("chain", ('        let Some(x) = std::env::var("TOOL")\n            .ok()\n'
                       "            .filter(|v| !v.is_empty())\n        else {\n"
                       '            eprintln!("unset");\n            return;\n        };\n',),
             "returns early without TOOL"),
            ("environment", ('        if std::env::var_os("TOOL").is_none() {\n            return;\n        }\n',),
             "returns early without TOOL"),
            ("says so", ('        if as_root() {\n            eprintln!(\n                "root"\n'
                         "            );\n            return;\n        }\n",),
             "returns early at `if as_root() {`"),
        ):
            with self.subTest(name):
                self.assertEqual(self.suspects(*arguments), why)

    def test_it_leaves_the_legitimate_shapes_alone(self):
        for name, body in {
            "a child its parent starts":
                '        let Some(root) = std::env::var_os("CHILD_ROOT") else {\n'
                "            return;\n        };\n",
            "a branch that checked something":
                "        if let Some(out) = child() {\n            assert!(out.ok);\n"
                "            return;\n        }\n",
            "an else that panics":
                '        let Some(row) = read() else {\n            panic!("no row");\n        };\n',
            "an ordinary variable": '        let home = std::env::var("HOME").unwrap();\n',
        }.items():
            with self.subTest(name):
                self.assertIsNone(self.suspects(body))

    def test_a_selected_test_that_reads_a_bank_is_accepted(self):
        selected = f"daemon {database_tests.EMPTY_TESTS[0]}"
        new = "daemon principals::tests::db_new"
        found = {selected: "reads PL_W1A_EMPTY_DSN", new: "reads PL_W1A_EMPTY_DSN"}
        self.assertEqual(silent_tests.unselected(found), {new: "reads PL_W1A_EMPTY_DSN"})


class StressProfileMatchesStartupCi(unittest.TestCase):
    """rust/ci/stress.py's shadow-refresh profile must give the tests what
    startup CI gives them. A renamed variable would make every stressed test
    return early, and an early return counts as run (#1333)."""

    def test_the_stress_profile_runs_and_feeds_the_tests_startup_ci_runs(self):
        sys.path.insert(0, str(HERE.parents[1] / "ci"))
        import stress
        profile = stress.CARGO_DATABASE_PROFILES["shadow-refresh"]
        self.assertEqual(tuple(profile["prefixes"]), startup_ci.SHADOW_DB_FILTERS)
        self.assertEqual(profile["fixture"]["dimension"], 1024)
        rust = HERE.parent / "src"
        sources = "".join((rust / name).read_text(encoding="utf-8")
                          for name in ("shadow_tests.rs", "service_shadow_tests.rs"))
        harness = (HERE / "startup_ci.py").read_text(encoding="utf-8")
        flags = [name for name in profile["env"] if name.startswith("PL_SHADOW_")]
        self.assertEqual(flags, ["PL_SHADOW_REFRESH_REQUIRED"])
        for name in (profile["dsn_env"], *flags, profile["fixture"]["env"], profile["ort_env"]):
            # Read by the Rust tests and set by startup CI under the same name.
            self.assertIn(f'"{name}"', sources, name)
            self.assertIn(name, harness, name)


if __name__ == "__main__":
    unittest.main()
