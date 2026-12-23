"""Startup CI's writer guard runs offline against a stubbed admin connection."""
from collections import Counter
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
                 "writer_session": lambda binary, env: {"accepted": True},
                 "ignored_tests": lambda *binaries: {"accepted": binaries == (Path("daemon"), Path("client"))},
                 **broken}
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
        self.assertLessEqual({"writer_tests", "every_ignored_test"}, set(result))
        self.assertTrue(all(value["accepted"] for value in result.values()))

    def test_a_group_that_cannot_start_fails_and_the_others_still_run(self):
        def no_server():
            raise RuntimeError("no server")
        result, seen = self.run_all(role_bank=no_server)
        self.assertEqual(result["role_tests"], {"error": "RuntimeError", "accepted": False})
        self.assertEqual([name for name, value in result.items() if not value["accepted"]], ["role_tests"])
        self.assertEqual(seen[-1][2], "PL_W2D_GUARD_DSN")


class SilentTests(unittest.TestCase):
    """No Rust test passes without its database, or stays ignored unnoticed
    (silent_tests.py)."""

    def test_every_bank_variable_is_read_where_a_missing_bank_panics(self):
        found = Counter()
        for path in sorted(silent_tests.RUST.glob("*/**/*.rs")):
            place = path.relative_to(silent_tests.RUST).as_posix()
            if "/target/" not in f"/{place}":
                found.update((place, name) for name in silent_tests.unsafe_names(path.read_text(encoding="utf-8")))
        self.assertEqual(dict(found), silent_tests.OLD,
                         "read a bank variable with `std::env::var(\"...\").expect(\"...\")`, so that its test fails "
                         "without a bank, and mark the test #[ignore]; a read that left goes from OLD")

    def test_it_judges_a_name_by_where_it_stands(self):
        for line, unsafe in {
            'let Ok(dsn) = std::env::var("PL_NEW_DSN") else { return };': True,
            'match env::var("PL_NEW_DSN") { Ok(dsn) => run(dsn), Err(_) => {} }': True,
            'let dsn = std::env::var("PL_NEW_DSN").unwrap_or_default();': True,
            'let dsn = setting("PL_NEW_DSN");': True, 'const BANK: &str = "PL_NEW_DSN";': True,
            'for key in ["PL_NEW_DSN"] {}': True, 'let dsn = env.get("PL_NEW_DSN");': True,
            'let dsn = option_env!("PL_NEW_DSN");': True,
            # A panic inside another call says nothing about a missing bank.
            'if let Some(c) = var("PL_NEW_DSN").ok().filter(|d| !d.is_empty()).map(|d| open(&d).unwrap()) {}': True,
            'let Some(c) = var("PL_NEW_DSN").ok().filter(|d| !d.is_empty()).map(|d| open(&d).expect("x")) else {};': True,
            'let Some(c) = var("PL_NEW_DSN").ok().map(|d| open(&d).unwrap()) else { return };': True,
            'let Some(d) = var("PL_NEW_DSN").ok().filter(|d| valid(d).unwrap()) else { return };': True,
            'let Some(d) = var("PL_NEW_DSN").ok().filter(|d| (valid(d)).expect("x")) else { return };': True,
            'let dsn = std::env::var("PL_NEW_DSN").expect("a bank");': False,
            'let dsn = var("PL_NEW_DSN")\n    .ok()\n    .filter(|d| !d.is_empty())\n    .unwrap();': False,
            'let dsn = var("PL_NEW_DSN").ok().filter(|d| !(d.trim().is_empty())).expect("a bank");': False,
            'let dsn = var("PL_NEW_DSN").ok().filter(|d| valid(d).unwrap()).expect("a bank");': False,
            'command.env("PL_NEW_DSN", dsn).env_remove("PL_NEW_DSN");': False,
            'assert!(error.contains("PL_NEW_DSN"));': False, 'std::env::remove_var("PL_NEW_DSN");': False,
            '// std::env::var("PL_NEW_DSN").ok()': False,
            'let source = r#"std::env::var("PL_NEW_DSN").ok()"#;': False,
            'let old = std::env::var("PSEUDOLIFE_MCP_DATABASE_URL").ok();': False,
        }.items():
            with self.subTest(line):
                self.assertEqual(silent_tests.unsafe_names(line), ["PL_NEW_DSN"] if unsafe else [])

    def test_an_ignored_test_is_selected_or_explained(self):
        from board import boundary
        named = [*database_tests.DAEMON_TESTS, *database_tests.CLIENT_TESTS, startup_ci.BANK_IDENTITY_CHECKS[0],
                 *(each.test for each in boundary.SELECTIONS.values()), silent_tests.KNOWN[next(iter(silent_tests.KNOWN))][0]]
        self.assertEqual(silent_tests.unselected(named), [])
        new = ["principals::tests::db_new", startup_ci.SHADOW_DB_FILTERS[0] + "new"]
        self.assertEqual(silent_tests.unselected([*named, *new]), new)
        listed = subprocess.CompletedProcess([], 0, "a::one: test\nb::two: test\n\n2 tests, 0 benchmarks\n", "")
        with patch.object(silent_tests.subprocess, "run", return_value=listed) as run, patch("sys.stderr"):
            self.assertEqual(database_tests.ignored_tests(Path("bin")),
                             {"left_out": ["a::one", "b::two"], "accepted": False})
        self.assertEqual(run.call_args.args[0], ["bin", "--list", "--ignored"])
        for nothing in (subprocess.CompletedProcess([], 0, "0 tests, 0 benchmarks\n", ""),
                        subprocess.CompletedProcess([], 101, "a::one: test\n", "")):
            with patch.object(silent_tests.subprocess, "run", return_value=nothing), self.assertRaises(ValueError):
                silent_tests.ignored_in(Path("bin"))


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
