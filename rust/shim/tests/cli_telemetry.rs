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
