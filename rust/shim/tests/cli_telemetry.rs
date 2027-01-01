#![forbid(unsafe_code)]
//! `pseudolife-mcp telemetry`: the answers that need no bank. Reading a bank is
//! covered by `rust/cli_harness/test_telemetry_native.py` on disposable databases.
mod common;
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("pseudolife-telemetry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(home: &Path, arguments: &[&str]) -> Output {
    run_with(home, arguments, &[])
}

fn run_with(home: &Path, arguments: &[&str], env: &[(&str, &std::ffi::OsStr)]) -> Output {
    let mut command =
        common::cli::cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")));
    command
        .arg("telemetry")
        .args(arguments)
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home)
        .env("LOCALAPPDATA", home)
        .env("XDG_CONFIG_HOME", home)
        .env("PATH", home.join("no-programs"));
    for (key, value) in env {
        command.env(key, value);
    }
    let output: Output = command.output().unwrap();
    output
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

#[test]
fn help_describes_the_report_and_its_limits() {
    let home = Directory::new();
    for flag in ["--help", "-h"] {
        let output = run(&home.0, &[flag]);
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        let help = text(&output.stdout);
        assert!(help.starts_with("usage: pseudolife-mcp telemetry report"));
        for needle in [
            "at most 366 days",
            "no agent-origin or other filter is applied",
            "never a query",
            "cut short",
        ] {
            assert!(help.contains(needle), "{needle}");
        }
    }
    let top = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(text(&top.stdout).contains("telemetry      report:"));
}

#[test]
fn usage_errors_exit_two_with_the_cause() {
    let home = Directory::new();
    for (arguments, expected) in [
        (vec![], "the following arguments are required: action"),
        (vec!["stats"], "invalid choice: 'stats'"),
        (vec!["report", "--bogus"], "unrecognized arguments: --bogus"),
        (
            vec!["report", "--since", "tomorrow"],
            "expected epoch seconds or an ISO 8601",
        ),
        (vec!["report", "--out", ""], "expected a file path"),
        (
            vec!["report", "--out", "--help"],
            "argument --out: expected one argument",
        ),
    ] {
        let output = run(&home.0, &arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        assert!(output.stdout.is_empty());
        assert!(text(&output.stderr).contains(expected), "{arguments:?}");
    }
}

#[test]
fn a_bad_window_is_refused_before_any_bank_is_touched() {
    let home = Directory::new();
    for (arguments, expected) in [
        (
            vec!["report", "--since", "1800000000", "--until", "1800000000"],
            "--since must be before --until",
        ),
        (
            vec!["report", "--since", "2000", "--until", "1000"],
            "--since must be before --until",
        ),
        (
            vec!["report", "--since", "0", "--until", "1800000000"],
            "at most 366 days",
        ),
    ] {
        let output = run(&home.0, &arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        assert!(output.stdout.is_empty());
        let stderr = text(&output.stderr);
        assert!(stderr.contains(expected), "{arguments:?}: {stderr}");
        assert!(stderr.starts_with("pseudolife-mcp telemetry: "), "{stderr}");
    }
}

#[test]
fn an_existing_output_file_is_never_replaced_and_is_refused_first() {
    let home = Directory::new();
    let target = home.0.join("report.jsonl");
    std::fs::write(&target, b"keep me").unwrap();
    let output = run(
        &home.0,
        &[
            "report",
            "--since",
            "1800000000",
            "--until",
            "1800086400",
            "--out",
            "report.jsonl",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("report.jsonl exists"), "{stderr}");
    assert!(stderr.contains("choose an unused --out path"), "{stderr}");
    assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
    assert_eq!(
        std::fs::read_dir(&home.0).unwrap().count(),
        1,
        "no staging file is left"
    );
}

#[test]
fn a_bank_less_shell_names_how_to_reach_one() {
    let home = Directory::new();
    // Windows also finds a docker.exe in its system folder, without PATH, and
    // one whose engine is stopped is another answer (`docker_silent.rs`).
    let absent = home.0.join("no-programs/docker");
    let output = run_with(
        &home.0,
        &["report", "--since", "1800000000", "--until", "1800086400"],
        &[("PSEUDOLIFE_DOCKER", absent.as_os_str())],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("PSEUDOLIFE_MCP_DATABASE_URL"), "{stderr}");
    assert!(stderr.contains("telemetry report"), "{stderr}");
}

// The container route runs the command through `docker exec`. These cases stand a
// fake `docker` in for it (a shell script, or a batch file on Windows) so the
// real spawn, pipes, deadlines, completeness check and `--out` publication run
// without a daemon or a database; the `inner` mode runs this same binary as the
// container would, against a database that never answers. They rest on process
// spawn and atomic replace, so they run on every platform and are stressed on
// hosted `windows-latest` before they join a required lane (CLAUDE.md).
const CANNED: &str = "{\"record\":\"meta\"}\n{\"record\":\"end\",\"records\":2}\n";

#[cfg(unix)]
fn fake_docker(home: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = home.join("fake-docker");
    std::fs::write(
        &path,
        r#"#!/bin/sh
case "$1" in
  inspect) case "$3" in *Running*) echo true;; *) echo rust;; esac; exit 0;;
  exec)
    if [ -n "$FAKE_ARGS" ]; then printf '%s\n' "$@" > "$FAKE_ARGS"; fi
    case "$FAKE_MODE" in
    ok) while IFS= read -r line; do printf '%s\n' "$line"; done < "$FAKE_REPORT"; exit 0;;
    old) echo "unknown mode 'telemetry'; see: pseudolife-mcp --help" >&2; exit 2;;
    broken) echo "Error response from daemon: container is restarting" >&2; exit 1;;
    hang)
      i=0
      while [ ! -e "$FAKE_RELEASE" ] && [ "$i" -lt 100 ]; do
        printf x >> "$FAKE_BEAT"; /bin/sleep 0.2; i=$((i+1))
      done
      exit 0;;
    inner)
      unset PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS
      shift
      while [ "$#" -gt 0 ] && [ "$1" != "pseudolife-mcp-daemon" ]; do
        if [ "$1" = "-e" ]; then export "$2"; shift; fi
        shift
      done
      shift; shift
      PSEUDOLIFE_MCP_DATABASE_URL="$FAKE_DB" exec "$FAKE_BIN" "$@";;
    *) echo '{"record":"meta"}'; exit 0;;
  esac;;
esac
exit 64
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

// Batch splits `--since=-1.0` at the `=` for %1, %2..., so the arguments are only
// ever read as `%*`, which keeps the text as it came. `inner` starts without the
// host's deadline variables, as a container would, and takes the read deadline
// only from a forwarded `-e` option (single digits, which is all a test uses).
// `hang` beats a file and ends by itself after about 20 s; `ping` is the only
// pause a batch file has, so it is called by its absolute path.
#[cfg(windows)]
fn fake_docker(home: &Path) -> PathBuf {
    let path = home.join("fake-docker.cmd");
    std::fs::write(
        &path,
        "@echo off\r\n\
if \"%~1\"==\"inspect\" goto inspect\r\n\
if \"%~1\"==\"exec\" goto exec\r\n\
exit /b 64\r\n\
:inspect\r\n\
if \"%~3\"==\"{{.State.Running}}\" (echo true) else (echo rust)\r\n\
exit /b 0\r\n\
:exec\r\n\
if defined FAKE_ARGS >\"%FAKE_ARGS%\" echo %*\r\n\
if \"%FAKE_MODE%\"==\"ok\" (type \"%FAKE_REPORT%\" & exit /b 0)\r\n\
if \"%FAKE_MODE%\"==\"old\" (echo unknown mode 'telemetry'; see: pseudolife-mcp --help 1>&2 & exit /b 2)\r\n\
if \"%FAKE_MODE%\"==\"broken\" (echo Error response from daemon: container is restarting 1>&2 & exit /b 1)\r\n\
if \"%FAKE_MODE%\"==\"hang\" goto hang\r\n\
if \"%FAKE_MODE%\"==\"inner\" goto inner\r\n\
echo {\"record\":\"meta\"}\r\n\
exit /b 0\r\n\
:hang\r\n\
set /a n=0\r\n\
:hangloop\r\n\
if exist \"%FAKE_RELEASE%\" exit /b 0\r\n\
if %n% geq 20 exit /b 3\r\n\
>>\"%FAKE_BEAT%\" echo x\r\n\
\"%SystemRoot%\\System32\\ping.exe\" -n 2 127.0.0.1 >nul\r\n\
set /a n+=1\r\n\
goto hangloop\r\n\
:inner\r\n\
set \"PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS=\"\r\n\
set \"PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS=\"\r\n\
set \"ALL=%*\"\r\n\
set \"AFTER=%ALL:*PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS=%\"\r\n\
for %%d in (1 2 3 4 5 6 7 8 9) do if \"%AFTER:~0,2%\"==\"=%%d\" set \"PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS=%%d\"\r\n\
set \"REST=%ALL:*telemetry =%\"\r\n\
set \"PSEUDOLIFE_DAEMON_EXEC=1\"\r\n\
set \"PSEUDOLIFE_MCP_DATABASE_URL=%FAKE_DB%\"\r\n\
\"%FAKE_BIN%\" telemetry %REST%\r\n\
exit /b %ERRORLEVEL%\r\n",
    )
    .unwrap();
    path
}

fn container(home: &Path, mode: &str, arguments: &[&str]) -> Output {
    container_with(home, mode, arguments, &[])
}

fn container_with(
    home: &Path,
    mode: &str,
    arguments: &[&str],
    extra: &[(&str, &std::ffi::OsStr)],
) -> Output {
    let docker = fake_docker(home);
    let report = home.join("canned.jsonl");
    std::fs::write(&report, CANNED).unwrap();
    let mut env: Vec<(&str, &std::ffi::OsStr)> = vec![
        ("PSEUDOLIFE_DOCKER", docker.as_os_str()),
        ("FAKE_MODE", std::ffi::OsStr::new(mode)),
        ("FAKE_REPORT", report.as_os_str()),
        (
            "FAKE_BIN",
            std::ffi::OsStr::new(env!("CARGO_BIN_EXE_pseudolife-stdio")),
        ),
    ];
    env.extend_from_slice(extra);
    run_with(home, arguments, &env)
}

fn staged_files(home: &Path) -> Vec<String> {
    std::fs::read_dir(home)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with('.'))
        .collect()
}

const WINDOW: [&str; 5] = ["report", "--since", "1800000000", "--until", "1800086400"];

#[test]
fn the_container_route_writes_a_complete_report_whole_or_to_stdout() {
    let home = Directory::new();
    let out = [WINDOW.as_slice(), &["--out", "report.jsonl"]].concat();
    let output = container(&home.0, "ok", &out);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("running it inside the pseudolife-mcp-daemon container"));
    assert_eq!(
        text(&std::fs::read(home.0.join("report.jsonl")).unwrap()),
        CANNED
    );
    assert!(staged_files(&home.0).is_empty(), "no staging file is left");
    let again = container(&home.0, "ok", &out);
    assert_eq!(again.status.code(), Some(2));
    assert!(text(&again.stderr).contains("choose an unused --out path"));
    let stdout = container(&home.0, "ok", &WINDOW);
    assert_eq!(stdout.status.code(), Some(0));
    assert_eq!(text(&stdout.stdout), CANNED);
}

#[test]
fn container_failures_name_their_cause_and_never_advise_an_update_they_did_not_diagnose() {
    for (mode, needle, forbidden) in [
        ("old", "predates this command", "container is restarting"),
        ("broken", "container is restarting", "update the daemon"),
        ("cut", "without its end record", "update the daemon"),
    ] {
        let home = Directory::new();
        let out = [WINDOW.as_slice(), &["--out", "failed.jsonl"]].concat();
        let output = container(&home.0, mode, &out);
        assert_eq!(output.status.code(), Some(2), "{mode}");
        assert!(output.stdout.is_empty(), "{mode}");
        let stderr = text(&output.stderr);
        assert!(stderr.contains(needle), "{mode}: {stderr}");
        assert!(!stderr.contains(forbidden), "{mode}: {stderr}");
        assert!(!home.0.join("failed.jsonl").exists(), "{mode}");
        assert!(staged_files(&home.0).is_empty(), "{mode}");
    }
}

// A negative value is only ever given joined (`--since=-86400`): a separate
// token starting with `-` reads as a missing value, at the host and inside alike.
const BEFORE_1970: [&str; 3] = ["report", "--since=-86400", "--until=86400"];

/// A listener that never accepts: a connection completes in the kernel and then
/// nothing ever answers, which is how a stalled database looks from outside.
struct SilentBank {
    _listener: std::net::TcpListener,
    url: String,
}

impl SilentBank {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        Self {
            url: format!("postgresql://user:pass@127.0.0.1:{port}/none?sslmode=disable"),
            _listener: listener,
        }
    }
}

/// A fake `docker` that stalls: it beats a file while it runs, ends by itself after
/// about 20 s, and ends at once when released. The guard releases it and, unless
/// the test has already proved it stopped, waits until it has, so a failing test
/// never leaves it running or removes its directory under it (the guard is
/// declared after the directory, so it drops first, panic or not).
struct Stalled {
    release: PathBuf,
    beat: PathBuf,
    proved_stopped: bool,
}

impl Stalled {
    fn new(home: &Path) -> Self {
        Self {
            release: home.join("release"),
            beat: home.join("beat"),
            proved_stopped: false,
        }
    }

    fn beats(&self) -> u64 {
        std::fs::metadata(&self.beat).map_or(0, |meta| meta.len())
    }

    /// The fake began and has stopped without ever being released: it was ended
    /// by the host. Two samples two seconds apart (the slowest fake beats about
    /// once a second) must agree.
    fn assert_ended_by_the_host(&mut self) {
        let first = self.beats();
        assert!(first > 0, "the stalled fake never started");
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert_eq!(
            self.beats(),
            first,
            "the stalled exec is still running after the host's deadline"
        );
        self.proved_stopped = true;
    }
}

impl Drop for Stalled {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.release, b"");
        if self.proved_stopped {
            return;
        }
        for _ in 0..20 {
            let before = self.beats();
            std::thread::sleep(std::time::Duration::from_millis(1500));
            if self.beats() == before {
                return;
            }
        }
    }
}

fn os(value: &str) -> &std::ffi::OsStr {
    std::ffi::OsStr::new(value)
}

fn assert_nothing_left(home: &Path, destination: &str) {
    assert!(!home.join(destination).exists(), "{destination} exists");
    assert!(staged_files(home).is_empty(), "a staging file is left");
}

fn assert_retry_publishes_the_report(home: &Path, destination: &str) {
    let out = [WINDOW.as_slice(), &["--out", destination]].concat();
    let retried = container(home, "ok", &out);
    assert_eq!(retried.status.code(), Some(0), "{}", text(&retried.stderr));
    assert_eq!(
        text(&std::fs::read(home.join(destination)).unwrap()),
        CANNED
    );
    assert!(staged_files(home).is_empty(), "no staging file is left");
}

#[test]
fn a_window_before_1970_reaches_the_container_as_single_tokens() {
    let home = Directory::new();
    let recorded = home.0.join("argv.txt");
    let output = container_with(
        &home.0,
        "ok",
        &BEFORE_1970,
        &[("FAKE_ARGS", recorded.as_os_str())],
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    // Batch files see the arguments as the process was started with them, quoted
    // where they hold an `=`; the quotes are not part of the tokens.
    let argv = text(&std::fs::read(&recorded).unwrap()).replace(['\n', '"'], " ");
    let argv = argv.split_whitespace().collect::<Vec<_>>().join(" ");
    // Split in two (`--since`, `-86400.0`), the container's parser would take the
    // value for another option and refuse the run.
    assert!(
        argv.contains("telemetry report --since=-86400.0 --until=86400.0"),
        "{argv}"
    );
    // With no seam set the exec arguments are the ordinary ones.
    assert!(!argv.contains("PSEUDOLIFE_TELEMETRY"), "{argv}");
}

#[test]
fn a_shortened_read_deadline_is_passed_to_the_container_so_the_host_never_preempts_it() {
    let home = Directory::new();
    let recorded = home.0.join("argv.txt");
    let output = container_with(
        &home.0,
        "ok",
        &WINDOW,
        &[
            ("FAKE_ARGS", recorded.as_os_str()),
            ("PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS", os("1")),
            ("PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS", os("30")),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let argv = text(&std::fs::read(&recorded).unwrap()).replace(['\n', '"'], " ");
    let argv = argv.split_whitespace().collect::<Vec<_>>().join(" ");
    // A real `docker exec` carries no host environment, so the deadline the host
    // waits for is handed to the container as an option, before its name; the
    // host's own wait is not.
    assert!(
        argv.contains("-e PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS=1 pseudolife-mcp-daemon"),
        "{argv}"
    );
    assert!(!argv.contains("CONTAINER_DEADLINE"), "{argv}");
}

#[test]
fn the_containers_own_deadline_refusal_arrives_before_the_hosts_and_a_retry_succeeds() {
    let home = Directory::new();
    let bank = SilentBank::new();
    let out = [BEFORE_1970.as_slice(), &["--out", "report.jsonl"]].concat();
    let started = std::time::Instant::now();
    // The inner run is this binary, started the way a container starts it: without
    // the host's deadline variables, taking only what `-e` hands it. It accepts the
    // negative window (its parser reads `--since=-86400.0`), connects, and then
    // waits on the silent bank for the 1 second the host passed on.
    let output = container_with(
        &home.0,
        "inner",
        &out,
        &[
            ("FAKE_DB", os(&bank.url)),
            ("PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS", os("1")),
            ("PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS", os("30")),
        ],
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(25),
        "the host waited for its own deadline"
    );
    assert_eq!(output.status.code(), Some(2), "{}", text(&output.stderr));
    assert!(output.stdout.is_empty());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("the read ran past 1 seconds"), "{stderr}");
    assert!(
        stderr.contains("the container run failed (exit 2)"),
        "{stderr}"
    );
    assert!(!stderr.contains("expected one argument"), "{stderr}");
    assert!(!stderr.contains("ran past 30 seconds"), "{stderr}");
    // It is the read's refusal, which points at the window, not the host's.
    assert!(
        stderr.contains("narrow it with --since and --until"),
        "{stderr}"
    );
    assert!(!stderr.contains("docker exec did not finish"), "{stderr}");
    assert_nothing_left(&home.0, "report.jsonl");
    assert_retry_publishes_the_report(&home.0, "report.jsonl");
}

#[test]
fn a_stalled_exec_is_ended_at_the_hosts_deadline_and_a_retry_on_the_same_path_succeeds() {
    let home = Directory::new();
    let mut stalled = Stalled::new(&home.0);
    let out = [WINDOW.as_slice(), &["--out", "report.jsonl"]].concat();
    let started = std::time::Instant::now();
    let output = container_with(
        &home.0,
        "hang",
        &out,
        &[
            ("FAKE_RELEASE", stalled.release.as_os_str()),
            ("FAKE_BEAT", stalled.beat.as_os_str()),
            ("PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS", os("1")),
            ("PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS", os("3")),
        ],
    );
    let waited = started.elapsed();
    assert_eq!(output.status.code(), Some(2), "{}", text(&output.stderr));
    assert!(output.stdout.is_empty());
    let stderr = text(&output.stderr);
    // The host's own wait says what is known (the wait expired, nothing written)
    // and where to look; it does not claim a phase or point at the window.
    assert!(
        stderr.contains("docker exec did not finish within 3 seconds"),
        "{stderr}"
    );
    assert!(stderr.contains("nothing was written"), "{stderr}");
    assert!(
        stderr.contains("check that Docker and the daemon container respond"),
        "{stderr}"
    );
    assert!(!stderr.contains("--since"), "{stderr}");
    assert!(!stderr.contains("the read ran past"), "{stderr}");
    assert!(
        waited >= std::time::Duration::from_millis(2500),
        "{waited:?}"
    );
    // Back at the host's deadline, not when the fake gives up by itself (about 20 s):
    // on Windows a fake left running holds the host's output open until it ends.
    assert!(waited < std::time::Duration::from_secs(12), "{waited:?}");
    assert_nothing_left(&home.0, "report.jsonl");
    // Ended with the deadline, not left behind (and never released to prove it).
    stalled.assert_ended_by_the_host();
    assert_retry_publishes_the_report(&home.0, "report.jsonl");
}

#[test]
fn deadline_settings_that_would_lengthen_or_invert_the_waits_are_refused_first() {
    let home = Directory::new();
    for (read, container, name) in [
        ("0", "30", "PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS"),
        ("241", "30", "PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS"),
        ("5", "5", "PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS"),
        (
            "5",
            "261",
            "PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS",
        ),
    ] {
        let output = run_with(
            &home.0,
            &WINDOW,
            &[
                ("PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS", os(read)),
                (
                    "PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS",
                    os(container),
                ),
            ],
        );
        assert_eq!(output.status.code(), Some(2), "{read}/{container}");
        assert!(output.stdout.is_empty());
        let stderr = text(&output.stderr);
        assert!(stderr.contains(name), "{read}/{container}: {stderr}");
        assert!(stderr.contains("whole seconds"), "{stderr}");
        // Refused before any bank or container is looked for.
        assert!(!stderr.contains("no bank found"), "{stderr}");
    }
    // A host wait alone must still clear the 240 s read a real container runs.
    let output = run_with(
        &home.0,
        &WINDOW,
        &[("PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS", os("240"))],
    );
    assert_eq!(output.status.code(), Some(2));
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains(
            "PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS must be whole seconds from 241 to 260"
        ),
        "{stderr}"
    );
}
