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
        cls.crates = silent_tests.crates()
        cls.tests, cls.loose = silent_tests.scan(cls.crates)

    def test_no_test_can_pass_or_sit_ignored_without_testing_anything(self):
        found = silent_tests.problems(self.tests, self.loose)
        self.assertFalse(found, "\n".join(["", *(f"{name}: {why}" for name, why in found.items())]))

    def test_the_scan_reads_every_test(self):
        for crate in self.crates:
            for path, text in crate.files.items():
                marked = len(silent_tests.TEST.findall(silent_tests.code(text)[0]))
                self.assertEqual(sum(fn.is_test for fn in silent_tests.functions(text)), marked, path.name)

    def test_the_scan_sees_every_test_a_harness_gives_a_bank(self):
        # Some 225 tests, whose fixtures read their bank in many ways.
        from board import boundary
        named = {*(f"client {name}" for name in database_tests.CLIENT_TESTS),
                 *(f"daemon {name}" for name in (*database_tests.DAEMON_TESTS, *startup_ci.BANK_IDENTITY_CHECKS,
                                                 *silent_tests.DRIVEN))}
        for crate in self.crates:
            for path, text in crate.files.items():
                for fn in silent_tests.functions(text):
                    name = "::".join((*crate.module(path), *fn.module, fn.name))
                    if fn.is_test and crate.name == "daemon" and (
                            name.startswith(startup_ci.SHADOW_DB_FILTERS)
                            or any(name == each.test if each.exact else name.startswith(each.test)
                                   for each in boundary.SELECTIONS.values())):
                        named.add(f"daemon {name}")
        self.assertGreater(len(named), 200)
        missed = sorted(name for name in named
                        if name not in self.tests or not self.tests[name].why.startswith("takes "))
        self.assertEqual(missed, [])
        for name in (*(f"daemon {name}" for name in database_tests.DAEMON_TESTS),
                     *(f"client {name}" for name in database_tests.CLIENT_TESTS)):
            self.assertTrue(self.tests[name].ignored, name)

    def test_every_listed_test_is_still_there(self):
        self.assertFalse(set(silent_tests.KNOWN) - set(self.tests), "remove these from KNOWN")
        for name, script in silent_tests.DRIVEN.items():
            self.assertIn(f"daemon {name}", self.tests)
            self.assertIn(f'"{name}"', (HERE / script).read_text(encoding="utf-8"), script)
        read = {name for crate in self.crates for text in crate.files.values()
                for name, _ in silent_tests.unsafe_names(text)}
        for name, script in silent_tests.OPTIONAL.items():
            self.assertIn(name, read, "remove it from OPTIONAL")
            self.assertRegex((HERE / script).read_text(encoding="utf-8"), rf"\b{name}\b")

    def scan(self, source, **others):
        """What the scan says of the test ``it`` in one made-up daemon file."""
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in {"lib": source, **others}.items():
                path = Path(tmp) / "src" / f"{name}.rs"
                path.parent.mkdir(exist_ok=True)
                path.write_text(text, encoding="utf-8")
            tests, loose = silent_tests.scan([silent_tests.Crate("daemon", Path(tmp))])
        found = silent_tests.problems(tests, loose)
        return [why.split(", and no harness")[0].split(": a test without")[0] for why in found.values()]

    def body(self, *lines, attributes="", extra=""):
        inside = "".join(f"        {line}\n" for line in lines)
        return f"mod tests {{\n{extra}    #[tokio::test]\n{attributes}    async fn it() {{\n{inside}    }}\n}}\n"

    def test_a_bank_variable_is_named_only_where_a_missing_bank_fails(self):
        loose, hidden = "read without `.expect(...)`", "named where its read cannot be judged"
        for name, before, lines, why in (
            ("let else", "", ('let Ok(dsn) = std::env::var("PL_NEW_DSN") else {', "    return;", "};"), loose),
            ("match", "", ('match std::env::var("PL_NEW_DSN") {', "    Ok(dsn) => run(dsn),", "    Err(_) => {}", "}"),
             loose),
            ("if let", "", ('if let Ok(dsn) = std::env::var("PL_NEW_DSN") {', "    run(dsn);", "}"), loose),
            ("default", "", ('let dsn = std::env::var("PL_NEW_DSN").unwrap_or_default();',), loose),
            ("wrapper", "", ('let dsn = setting("PL_NEW_DSN");',), hidden),
            ("constant", 'const BANK: &str = "PL_NEW_DSN";\n', ("let dsn = std::env::var(BANK).ok();",), hidden),
            ("static", 'pub static BANK: &str = "PL_NEW_DSN";\n', ("run();",), hidden),
            ("local", "", ('let key = "PL_NEW_DSN";', "let dsn = std::env::var(key).ok();"), hidden),
            ("list", "", ('for key in ["PL_NEW_DSN"] {', "    run(std::env::var(key));", "}"), hidden),
            ("map", "", ('let dsn = env.get("PL_NEW_DSN");',), hidden),
            ("macro", "", ('let dsn = option_env!("PL_NEW_DSN");',), hidden),
        ):
            with self.subTest(name):
                self.assertIn(why, self.scan(before + self.body(*lines)))
        for name, lines in {
            "handed to a child": ('Command::new(exe).env("PL_NEW_DSN", dsn).env_remove("PL_NEW_DSN");',),
            "cleared": ('unsafe { std::env::remove_var("PL_NEW_DSN") };',),
            "looked for": ('assert!(error.contains("PL_NEW_DSN"));',),
            "a comment": ('// std::env::var("PL_NEW_DSN").ok()', "run();"),
            "a string": ('let source = r#"let d = std::env::var("PL_NEW_DSN").ok();"#;',),
            "the product's own setting": ('let old = std::env::var("PSEUDOLIFE_MCP_DATABASE_URL").ok();',),
        }.items():
            with self.subTest(name):
                self.assertEqual(self.scan(self.body(*lines)), [])

    def test_a_test_that_takes_a_bank_needs_a_selection(self):
        """However the bank reaches it, and however a missing one is handled."""
        read = 'std::env::var("PL_NEW_DSN").ok().filter(|d| !d.is_empty()).expect("a bank")'
        helpers = (f"pub fn dsn() -> String {{\n    {read}\n}}\n\n"
                   "pub async fn bank() -> Client {\n    connect(&dsn()).await\n}\n\n"
                   "pub struct Bank;\n\nimpl Bank {\n    pub fn open() -> Self {\n        dsn();\n        Bank\n    }\n}\n")
        inside = helpers.replace("\n", "\n    ").rstrip(" ")
        elsewhere = {"fixture": helpers}
        lib = "#[cfg(test)]\nmod fixture;\n#[cfg(test)]\n"
        for name, source, others in (
            ("itself", self.body(f"let dsn = {read};"), {}),
            ("a helper beside it", self.body("let c = bank().await;", extra="    " + inside), {}),
            ("a helper of the module around it", lib + self.body("let c = super::fixture::bank().await;"), elsewhere),
            ("a helper by its path", lib + self.body("let c = crate::fixture::bank().await;"), elsewhere),
            ("an imported helper", lib + self.body(
                "let c = bank().await;", extra="    use crate::fixture::{bank, other};\n\n"), elsewhere),
            ("a type", lib + self.body("let b = Bank::open();", extra="    use crate::fixture::Bank;\n\n"), elsewhere),
        ):
            for attributes in ("", '    #[ignore = "by hand"]\n'):
                with self.subTest(name, attributes=attributes):
                    marked = source.replace("    async fn it", f"{attributes}    async fn it")
                    self.assertEqual(self.scan(marked, **others), ["takes PL_NEW_DSN"])
        same_name = lib + self.body("let c = bank().await;", extra="    async fn bank() -> Coins {\n        coins()\n    }\n\n")
        self.assertEqual(self.scan(same_name, **elsewhere), [], "another helper of that name")
        old = self.body("if let Some(d) = bank() {", "    run(d);", "}", extra=(
            '    fn dsn() -> Option<String> {\n        std::env::var("PL_SHADOW_REFRESH_DSN").ok()\n    }\n\n'
            "    fn bank() -> Option<String> {\n        dsn()\n    }\n\n"))
        self.assertEqual(self.scan(old), ["takes PL_SHADOW_REFRESH_DSN"])

    def test_an_ignored_test_needs_a_harness_that_asks_for_ignored_tests(self):
        for attributes, why in (('    #[ignore = "too slow"]\n', "is ignored: too slow"),
                                ("    #[ignore]\n", "is ignored: no reason given"),
                                ('    #[ignore = "too \\\n        slow"]\n', "is ignored: too \\\n        slow")):
            self.assertEqual(self.scan(self.body("run();", attributes=attributes)), [why])
        child = '    #[test]\n    #[ignore = "a child"]\n    fn child() {\n    }\n\n'
        for name, line, runs in (
            ("started", 'Command::new(exe).args(["--ignored", "--exact", "tests::child"]);', True),
            ("started without --ignored", 'Command::new(exe).args(["--exact", "tests::child"]);', False),
            ("printed", 'eprintln!("child");', False),
            ("another module's", 'Command::new(exe).args(["--ignored", "--exact", "other::child"]);', False),
        ):
            with self.subTest(name):
                self.assertEqual(self.scan(self.body(line, extra=child)), [] if runs else ["is ignored: a child"])
        for name, ignored, runs in (
                (database_tests.EMPTY_TESTS[0], True, True), (startup_ci.BANK_IDENTITY_CHECKS[0], True, True),
                (startup_ci.BANK_IDENTITY_CHECKS[0], False, False),
                (startup_ci.SHADOW_DB_FILTERS[0] + "new", False, True),
                (startup_ci.SHADOW_DB_FILTERS[0] + "new", True, False), ("principals::tests::db_new", True, False)):
            with self.subTest(name=name, ignored=ignored):
                self.assertEqual(silent_tests.selected(f"daemon {name}", ignored), runs)

    def test_it_names_each_way_of_giving_up(self):
        for name, lines, why in (
            ("let else", ("let Some(tool) = find_tool() else {", "    return;", "};"),
             "returns early at `let Some(tool) = find_tool() else {`"),
            ("one line", ("let Some(tool) = find_tool() else { return };",),
             "returns early at `let Some(tool) = find_tool() else { return };`"),
            ("chain", ('let Some(x) = std::env::var("TOOL")', "    .ok()", "    .filter(|v| !v.is_empty())",
                       "else {", '    eprintln!("unset");', "    return;", "};"), "returns early without TOOL"),
            ("environment", ('if std::env::var_os("TOOL").is_none() {', "    return;", "}"),
             "returns early without TOOL"),
            ("arm", ("let tool = match find_tool() {", "    Some(tool) => tool,", "    None => return,", "};"),
             "returns early at `None => return,`"),
            ("arm with a block", ("match find_tool() {", "    Ok(tool) => run(tool),", "    Err(_) => {",
                                  "        clean();", "        return;", "    }", "}"),
             "returns early at `Err(_) => {`"),
            ("other arm", ("match find_tool() {", "    Some(tool) => run(tool),", "    _ => return,", "}"),
             "returns early at `_ => return,`"),
            ("a result", ("let Some(tool) = find_tool() else {", "    return Ok(());", "};"),
             "returns early at `let Some(tool) = find_tool() else {`"),
            ("around the innermost block", ("match find_tool() {", "    Some(tool) => run(tool),", "    None => {",
                                            "        if let Some(dir) = scratch {", "            clean(dir);",
                                            "            return;", "        }", "    }", "}"),
             "returns early at `None => {`"),
            ("says so, then cleans up", ("if as_root() {", "    eprintln!(", '        "skipped"', "    );",
                                         "    clean();", "    return;", "}"), "returns early at `if as_root() {`"),
            ("in a loop", ("for case in cases {", "    if as_root() {", '        eprintln!("skipped");',
                           "        return;", "    }", "}"), "returns early at `if as_root() {`"),
        ):
            with self.subTest(name):
                self.assertEqual(self.scan(self.body(*lines)), [why])

    def test_it_leaves_the_legitimate_shapes_alone(self):
        starts = 'fn start() {\n    Command::new(exe).env("CHILD_ROOT", root);\n}\n'
        script = 'fn start() {\n    write(format!("export CHILD_ROOT=\'{}\'", root));\n}\n'
        child = self.body('let Some(root) = std::env::var_os("CHILD_ROOT") else {', "    return;", "};")
        for name, source in {
            "a child its parent starts": starts + child, "a child a script starts": script + child,
            "a branch that checked something": self.body(
                "if let Some(out) = child() {", "    assert!(out.ok);", "    return;", "}"),
            "an else that panics": self.body("let Some(row) = read() else {", '    panic!("no row");', "};"),
            "a closure's own return": self.body(
                "let read = move || {", "    let Some(row) = next() else {", "        return;", "    };", "};"),
            "a bare condition": self.body("if rerun() {", "    return;", "}"),
            "one case of many": self.body("match mode {", "    \"a\" => run(),", "    _ => return,", "}"),
        }.items():
            with self.subTest(name):
                self.assertEqual(self.scan(source), [])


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
