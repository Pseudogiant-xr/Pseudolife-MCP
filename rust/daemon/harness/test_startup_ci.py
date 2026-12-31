"""Startup CI's writer guard runs offline against a stubbed admin connection."""
import contextlib
import importlib
import io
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
import random_bank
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
        stdout = "test result: ok. 1 passed; 0 failed\n"
        stderr = ""
        if command[3].endswith("::a_lost_acknowledgement_does_not_confirm_a_quarantine"):
            stdout += "fixture note ID: 42\n"
            stderr = "dream: quarantine candidate memory IDs [42] awaiting acknowledgement\n"
        return subprocess.CompletedProcess(command, 0, stdout, stderr)
    if "PL_SHADOW_REFRESH_DSN" in env:
        assert command[1] == "--ignored"
        assert all(f in command for f in startup_ci.SHADOW_DB_FILTERS)
        return subprocess.CompletedProcess(
            command, 0, f"test result: ok. {startup_ci.SHADOW_DB_TESTS} passed; 0 failed\n", "")
    assert command[1:3] == ["--ignored", "--exact"]
    if "PL_PGS_MUTATION_DSN" in env:
        return subprocess.CompletedProcess(command, 0, "1 passed\n", "")
    if env.get("PSEUDOLIFE_DAEMON_MUTANT") == "startup-skip-writer-guard":
        return subprocess.CompletedProcess(
            command, 101, "1 failed\n",
            'seating inherited the abandoned transaction: [("retired", 1)]\n')
    return subprocess.CompletedProcess(command, 0, "1 passed\n", "")


FIXTURE = {"PL_SHADOW_EMBED_FIXTURE": "model", "ORT_DYLIB_PATH": "runtime"}


class Disposable:
    """The pgdisposable calls a step makes, recorded."""
    SLICE, PREFIX = "pgs", "pl_cf_pgs_"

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


class BankIdentityChecks(unittest.TestCase):
    def test_a_check_that_hangs_shows_its_output_and_the_others_still_run(self):
        def run(command, **kw):
            if command[3] == startup_ci.RANDOM_BANK_TEST:
                raise subprocess.TimeoutExpired(command, kw["timeout"], stderr=b"seed=17\n")
            return fake_run(command, **kw)
        pg, shown = Disposable(), io.StringIO()
        with patch.object(startup_ci.subprocess, "run", side_effect=run), \
                patch.object(startup_ci, "shadow_fixture", return_value=FIXTURE), \
                contextlib.redirect_stderr(shown):
            result = startup_ci.bank_identity_checks(Path("daemon-test"), {}, pg)
        self.assertEqual([test for test, value in result.items() if not value["accepted"]],
                         [startup_ci.RANDOM_BANK_TEST])
        self.assertEqual(list(result), list(startup_ci.BANK_IDENTITY_CHECKS))
        self.assertIn("seed=17\n", shown.getvalue())
        self.assertEqual(pg.created, pg.dropped)


class RandomBank(unittest.TestCase):
    def run_script(self, listed):
        def run(command, **kw):
            return subprocess.CompletedProcess(command, 0, listed if "--list" in command else "", "")
        pg = Disposable()
        with patch.object(random_bank.subprocess, "run", side_effect=run), \
                patch.object(random_bank, "shadow_fixture", return_value=FIXTURE), \
                patch.dict(sys.modules, {"pgdisposable": pg}), \
                patch.dict(os.environ), contextlib.redirect_stderr(io.StringIO()):
            return random_bank.main(["--seeds", "1..2", "--rust-test-bin", "daemon-test"])

    def test_a_binary_without_the_test_is_not_a_pass(self):
        self.assertEqual(self.run_script("0 tests, 0 benchmarks\n"), 2)

    def test_a_binary_with_the_test_runs_it(self):
        self.assertEqual(self.run_script(f"{startup_ci.RANDOM_BANK_TEST}: test\n\n1 test, 0 benchmarks\n"), 0)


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
                        tempfile.TemporaryDirectory() as tmp:
                    output = Path(tmp) / "startup.json"
                    code = startup_ci.writer_guard(Path("daemon-test"), {}, output)
                    result = json.loads(output.read_text(encoding="utf-8"))
        finally:
            sys.modules.pop("pgdisposable", None)
            if saved is not None:
                sys.modules["pgdisposable"] = saved
        self.assertEqual(code, 0)
        self.assertEqual(set(result), {"control", "hydration_rows", "mutant", "shadow_refresh",
                                      *identity_checks})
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
    """The database tests (#2504): a group passes only when exactly the
    tests it names ran and passed."""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.scratch = Path(scratch.name)
        self.output = self.scratch / "result.json"

    def executable(self, name="bin", mode=0o755):
        path = self.scratch / name
        path.write_bytes(b"")
        path.chmod(mode)
        return path

    def run_tests(self, outcome, tests=("a::one", "a::two"), binary=None):
        with patch.object(database_tests.subprocess, "run", side_effect=[outcome]) as run, \
                patch("sys.stdout"), patch("sys.stderr"):
            result = database_tests.run_tests(binary or self.executable(), tests, {"PSEUDOLIFE_DAEMON_MUTANT": "x"},
                                              "PL_W1A_TEST_DSN", "dsn")
        return result, run.call_args

    def test_exactly_the_named_tests_passing_is_accepted(self):
        result, call = self.run_tests(libtest("a::one", "a::two"))
        self.assertTrue(result["accepted"], result)
        self.assertEqual(call.args[0], [str(self.scratch / "bin"), "--include-ignored", "--exact",
                                        "a::one", "a::two", "--test-threads=1"])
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

    def test_the_groups_hold_the_73_tests_once_each(self):
        tests = [*database_tests.DAEMON_TESTS, *database_tests.CLIENT_TESTS, *database_tests.CLIENT_COMMANDS]
        self.assertEqual(len(tests), 73)
        self.assertEqual(len(set(tests)), 73)

    def run_all(self, binaries=(Path("daemon"), Path("client")), **broken):
        seen = []

        def run_tests(binary, tests, env, variable, dsn):
            seen.append((str(binary), tests, variable, dsn))
            return {"accepted": True}

        def without_a_database(program, binary, env):
            seen.append((str(binary), "none"))
            return {"accepted": True}

        @contextlib.contextmanager
        def bank(pg, slice_id):
            yield slice_id

        @contextlib.contextmanager
        def role_bank():
            yield "roles"

        fakes = {"run_tests": run_tests, "bank": bank, "role_bank": role_bank,
                 "without_a_database": without_a_database,
                 "writer_session": lambda binary, env: {"accepted": True},
                 **broken}
        with patch.multiple(database_tests, **fakes), patch("sys.stderr"), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            result = database_tests.run_all(*binaries, {}, None, self.output)
        self.printed = out.getvalue().splitlines()[-1]
        self.assertEqual(json.loads(self.output.read_text(encoding="utf-8")), result)
        return result, seen

    def test_every_group_runs_on_the_bank_it_needs(self):
        result, seen = self.run_all()
        commands = [("client", (database_tests.BLANK_IMPORT,), "PL_W1A_EMPTY_DSN", "w1a")]
        for test in database_tests.CLIENT_COMMANDS[1:]:
            commands.extend([("daemon", (database_tests.CREATE_BANK,), "PL_W1A_OPEN_DSN", "w1a"),
                             ("client", (test,), "PL_W1A_TEST_DSN", "w1a")])
        self.assertEqual(seen, [
            ("daemon", "none"), ("client", "none"),
            ("daemon", (database_tests.CREATE_BANK,), "PL_W1A_OPEN_DSN", "w1a"),
            ("daemon", database_tests.BANK_TESTS, "PL_W1A_TEST_DSN", "w1a"),
            ("client", database_tests.CLIENT_TESTS, "PL_W1A_TEST_DSN", "w1a"),
            *commands,
            ("daemon", database_tests.ROLE_TESTS, "PL_W1A_TEST_DSN", "roles"),
            ("daemon", database_tests.EMPTY_TESTS, "PL_W1A_EMPTY_DSN", "w1a"),
            ("daemon", database_tests.TRACE_TESTS, "PL_W2D_GUARD_DSN", "w2d")])
        self.assertIn("writer_tests", result)
        self.assertTrue(all(value["accepted"] for value in result.values()))
        self.assertEqual(self.printed, "database tests: all ran and passed")

    def test_a_group_that_cannot_start_fails_and_the_others_still_run(self):
        def no_server():
            raise RuntimeError("no server")
        result, seen = self.run_all(role_bank=no_server)
        self.assertEqual(result["role_tests"], {"error": "RuntimeError", "accepted": False})
        self.assertEqual([name for name, value in result.items() if not value["accepted"]], ["role_tests"])
        self.assertEqual(self.printed, "database tests: FAIL (role_tests)")
        self.assertEqual(seen[-1][2], "PL_W2D_GUARD_DSN")

    def test_a_run_that_is_cut_off_leaves_the_finished_groups_in_its_result(self):
        def cut_off(binary, env):
            raise KeyboardInterrupt
        with self.assertRaises(KeyboardInterrupt):
            self.run_all(writer_session=cut_off)
        self.assertEqual(set(json.loads(self.output.read_text(encoding="utf-8"))),
                         {"daemon_without_a_database", "client_without_a_database", "bank_created", "bank_tests",
                          "client_tests", "client_commands", "role_tests", "empty_tests", "trace_tests"})

    def test_a_runnable_executable_is_left_alone(self):
        with patch.object(Path, "chmod", side_effect=PermissionError(1, "not the owner")):
            path = self.scratch / "shared"
            path.write_bytes(b"")
            os.chmod(path, 0o755)
            self.assertTrue(self.run_tests(libtest("a::one", "a::two"), binary=path)[0]["accepted"])

    @unittest.skipIf(os.name == "nt", "Windows has no right to run a file")
    def test_a_downloaded_executable_becomes_runnable(self):
        path = self.executable(mode=0o644)
        self.assertTrue(self.run_tests(libtest("a::one", "a::two"), binary=path)[0]["accepted"])
        self.assertTrue(os.access(path, os.X_OK))

    @unittest.skipIf(os.name == "nt", "Windows has no right to run a file")
    def test_an_executable_that_cannot_run_fails_only_its_own_group(self):
        # The client's file belongs to another user; the daemon's is fine.
        daemon, client = self.executable("daemon"), self.executable("client", mode=0o644)
        chmod = Path.chmod

        def refuse(path, mode, **kwargs):
            if path == client:
                raise PermissionError(1, "Operation not permitted")
            chmod(path, mode, **kwargs)

        def run(command, **kwargs):
            tests = [word for word in command[1:] if "::" in word]
            return libtest(*tests)

        with patch.object(Path, "chmod", refuse), \
                patch.object(database_tests.subprocess, "run", side_effect=run):
            result, _ = self.run_all(run_tests=database_tests.run_tests, binaries=(daemon, client))
        self.assertEqual([name for name, value in result.items() if not value["accepted"]],
                         ["client_tests", "client_commands"])
        self.assertEqual(set(result), {"daemon_without_a_database", "client_without_a_database", "bank_created",
                                       "bank_tests", "client_tests", "client_commands", "role_tests", "empty_tests", "trace_tests",
                                       "writer_tests"})
        missing = self.scratch / "absent"
        self.assertFalse(self.run_tests(libtest("a::one", "a::two"), binary=missing)[0]["accepted"])

    def test_one_refused_group_fails_the_run(self):
        arguments = ["--rust-test-bin", "daemon", "--client-test-bin", "client", "--out", str(self.output)]
        for accepted in (True, False):
            with patch.dict(sys.modules, {"pgdisposable": Disposable()}), \
                    patch.object(database_tests, "run_all",
                                 return_value={"a": {"accepted": True}, "b": {"accepted": accepted}}):
                self.assertEqual(database_tests.main(arguments), int(not accepted))


class OnlyItsOwnServer(unittest.TestCase):
    """A connection string that names its server still goes elsewhere when the
    shell has PGHOSTADDR or PGSERVICE: libpq fills in what the string leaves out."""

    def test_the_role_bank_connects_to_the_server_it_started(self):
        from rust.ci import disposable_postgres
        import psycopg
        seen = []

        def connect(*args, **kwargs):
            seen.append((args, kwargs, os.environ.get("PGHOSTADDR")))
            return contextlib.nullcontext(Connection())

        server = disposable_postgres.Server(name="roles", data_dir=Path("d"), pgdata=Path("d"), port=55432, pid=1,
                                            password="synthetic", owned=False)
        with patch.dict(os.environ, {"PGHOSTADDR": "10.0.0.5"}), patch.object(psycopg, "connect", connect), \
                patch.object(disposable_postgres, "start", return_value=server), \
                patch.object(server, "stop", return_value=True), database_tests.role_bank() as dsn:
            self.assertTrue(dsn.endswith("@127.0.0.1:55432/pl_cf_w1a_roles"), dsn)
        self.assertEqual([kwargs.get("dbname") for _, kwargs, _ in seen], ["postgres", "pl_cf_w1a_roles"])
        for args, kwargs, ambient in seen:
            self.assertEqual((args, kwargs["hostaddr"], kwargs["port"], ambient), ((), "127.0.0.1", 55432, None))

    def test_a_harness_that_makes_banks_drops_what_would_redirect_it(self):
        repo = str(HERE.parents[2])
        env = dict(os.environ, PGHOSTADDR="10.0.0.5", PGSERVICE="other", PGUSER="kept",
                   PYTHONPATH=os.pathsep.join([str(HERE), repo]))
        for module in ("pgdisposable", "rust.cli_harness.rows._bank", "rust.cli_harness.rows._cluster"):
            with self.subTest(module):
                run = subprocess.run([sys.executable, "-c", f"import os, {module}; "
                                      "print(*(os.environ.get(k) for k in ('PGHOSTADDR', 'PGSERVICE', 'PGUSER')))"],
                                     env=env, cwd=repo, capture_output=True, text=True, timeout=60)
                self.assertEqual(run.stdout.split(), ["None", "None", "kept"], run.stderr[-500:])

    def test_the_live_bank_guard_still_knows_that_a_service_chose_the_bank(self):
        repo = str(HERE.parents[2])
        ask = ("; from rust.harness_support import database_guard as guard\ntry: print(guard.is_production_database("
               "'pl_cf_pgs_1'))\nexcept guard.ProductionDatabaseError: print('refused')")
        base = {key: value for key, value in os.environ.items() if key != "_PSEUDOLIFE_PRODUCTION_DB"}
        for live, service, expected in (
                # The service's bank is not knowable here, whatever PGDATABASE says.
                ("host=localhost", "live", "refused"), ("host=localhost service=live", None, "refused"),
                # The address names its bank, or no service has a say.
                ("host=localhost dbname=other", "live", "False"), ("host=localhost", None, "False")):
            env = dict(base, PSEUDOLIFE_MCP_DATABASE_URL=live, PGDATABASE="other",
                       PYTHONPATH=os.pathsep.join([str(HERE), repo]))
            env.pop("PGSERVICE", None)
            if service:
                env["PGSERVICE"] = service
            for module in ("pgdisposable", "rust.cli_harness.rows._bank", "rust.cli_harness.rows._cluster"):
                with self.subTest(module, live=live, service=service):
                    run = subprocess.run([sys.executable, "-c", f"import {module}{ask}"], env=env, cwd=repo,
                                         capture_output=True, text=True, timeout=60)
                    self.assertEqual(run.stdout.strip(), expected, run.stderr[-500:])


class StressProfileMatchesStartupCi(unittest.TestCase):
    """rust/ci/stress.py's shadow-refresh profile must give the tests what
    startup CI gives them, or every stressed test fails (#1333)."""

    def test_the_stress_profile_runs_and_feeds_the_tests_startup_ci_runs(self):
        sys.path.insert(0, str(HERE.parents[1] / "ci"))
        import stress
        profile = stress.CARGO_DATABASE_PROFILES["shadow-refresh"]
        self.assertEqual(tuple(profile["prefixes"]), startup_ci.SHADOW_DB_FILTERS)
        self.assertEqual(profile["fixture"]["dimension"], 1024)
        rust = HERE.parent / "src"
        sources = "".join((rust / name).read_text(encoding="utf-8")
                          for name in ("../../shared/bank_for_tests.rs", "service_shadow_tests.rs"))
        harness = (HERE / "startup_ci.py").read_text(encoding="utf-8")
        for name in (profile["dsn_env"], profile["fixture"]["env"], profile["ort_env"]):
            # Read by the Rust tests and set by startup CI under the same name.
            self.assertIn(f'"{name}"', sources, name)
            self.assertIn(name, harness, name)


if __name__ == "__main__":
    unittest.main()
