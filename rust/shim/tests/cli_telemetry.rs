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
    let output = run(
        &home.0,
        &["report", "--since", "1800000000", "--until", "1800086400"],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("PSEUDOLIFE_MCP_DATABASE_URL"), "{stderr}");
    assert!(stderr.contains("telemetry report"), "{stderr}");
}

// The container route runs the command through `docker exec`. These cases stand a
// fake `docker` in for it (a shell script, or a batch file on Windows) so the
// real spawn, pipes, completeness check and `--out` publication run without a
// daemon or a database. On Windows they are ignored by default: they rest on
// process spawn and atomic replace, which first need 20 clean hosted
// `windows-latest` runs (CLAUDE.md); run them on the Windows dev VM with
// `--ignored`.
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
  exec) case "$FAKE_MODE" in
    ok) while IFS= read -r line; do printf '%s\n' "$line"; done < "$FAKE_REPORT"; exit 0;;
    old) echo "unknown mode 'telemetry'; see: pseudolife-mcp --help" >&2; exit 2;;
    broken) echo "Error response from daemon: container is restarting" >&2; exit 1;;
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
if \"%FAKE_MODE%\"==\"ok\" (type \"%FAKE_REPORT%\" & exit /b 0)\r\n\
if \"%FAKE_MODE%\"==\"old\" (echo unknown mode 'telemetry'; see: pseudolife-mcp --help 1>&2 & exit /b 2)\r\n\
if \"%FAKE_MODE%\"==\"broken\" (echo Error response from daemon: container is restarting 1>&2 & exit /b 1)\r\n\
echo {\"record\":\"meta\"}\r\n\
exit /b 0\r\n",
    )
    .unwrap();
    path
}

fn container(home: &Path, mode: &str, arguments: &[&str]) -> Output {
    let docker = fake_docker(home);
    let report = home.join("canned.jsonl");
    std::fs::write(&report, CANNED).unwrap();
    run_with(
        home,
        arguments,
        &[
            ("PSEUDOLIFE_DOCKER", docker.as_os_str()),
            ("FAKE_MODE", std::ffi::OsStr::new(mode)),
            ("FAKE_REPORT", report.as_os_str()),
        ],
    )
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
#[cfg_attr(
    windows,
    ignore = "process spawn and atomic replace: run on the Windows dev VM with --ignored"
)]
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
#[cfg_attr(
    windows,
    ignore = "process spawn and atomic replace: run on the Windows dev VM with --ignored"
)]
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
