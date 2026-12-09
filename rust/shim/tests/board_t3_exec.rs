//! The T3 executor's process side against a fake `t3` CLI
//! (docs/specs/2026-12-09-board-wake-across-hosts.md §4.7, tests 15 and 16).
//!
//! Real-spawn tests in this file (each starts a process and waits on it, so
//! a change to how they do so needs the hosted windows-latest stress loop):
//! `the_fake_cli_gets_exactly_the_notice_on_stdin_and_the_id_in_argv`,
//! `a_refusal_on_stderr_is_read_through_the_pipe`,
//! `a_cli_that_overruns_its_timeout_is_killed_and_unknown`.
mod board_fixture;
use board_fixture::Home;
use pseudolife_stdio::board::t3_exec::{
    LAUNCH_WINDOW, NotStarted, Outcome, notice, resolve_cli, send,
};
use std::{collections::HashMap, path::PathBuf, time::Duration};
use tokio_util::sync::CancellationToken;

const ID: &str = "mcp:launch:0123abcd";
/// Set in this test process so the spawn tests can show it never reaches
/// the child: the bearer travels in a `PSEUDOLIFE_*` variable.
const SECRET: &str = "PSEUDOLIFE_MCP_TOKEN";

fn cli_name() -> &'static str {
    if cfg!(windows) { "t3.cmd" } else { "t3" }
}

/// Write the fake CLI at `<home>/.t3/bin/<t3>`. On Linux a shell writes it,
/// so no descriptor of this process names the file when another test forks
/// (ETXTBSY), as `board_doorbell.rs` does.
fn fake(home: &Home, body: &str) -> PathBuf {
    let bin = home.0.join(".t3").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join(cli_name());
    #[cfg(windows)]
    std::fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(
            std::process::Command::new("/bin/sh")
                .args(["-c", "printf '%s' \"$2\" > \"$1\"", "sh"])
                .arg(&path)
                .arg(body)
                .status()
                .unwrap()
                .success()
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn env_of(home: &Home) -> HashMap<&'static str, String> {
    HashMap::from([(
        "T3CODE_HOME",
        home.0.join(".t3").to_string_lossy().into_owned(),
    )])
}

fn secret_in_this_process() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: set once, before any spawn in this binary reads the
    // environment, and never changed again.
    ONCE.call_once(|| unsafe { std::env::set_var(SECRET, "fixture-bearer") });
}

// --- resolution (no spawn) ------------------------------------------------

#[test]
fn the_default_cli_under_the_t3_home_is_resolved() {
    let home = Home::new();
    let cli = fake(&home, "x");
    let env = env_of(&home);
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), Some(cli));
}

#[test]
fn an_explicit_cli_path_must_be_inside_the_t3_home_and_has_no_fallback() {
    let home = Home::new();
    let cli = fake(&home, "x");
    let mut env = env_of(&home);
    env.insert("T3CODE_CLI_PATH", cli.to_string_lossy().into_owned());
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), Some(cli.clone()));
    // Outside the home: refused, though the default exists.
    let outside = home.0.join(cli_name());
    std::fs::copy(&cli, &outside).unwrap();
    env.insert("T3CODE_CLI_PATH", outside.to_string_lossy().into_owned());
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
    // Inside but missing: refused, with no fallback to the default.
    let missing = home.0.join(".t3").join("bin").join("other");
    env.insert("T3CODE_CLI_PATH", missing.to_string_lossy().into_owned());
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
    // Relative, or climbing out with `..`.
    env.insert("T3CODE_CLI_PATH", format!("bin/{}", cli_name()));
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
    let climbing = home
        .0
        .join(".t3")
        .join("bin")
        .join("..")
        .join("bin")
        .join(cli_name());
    env.insert("T3CODE_CLI_PATH", climbing.to_string_lossy().into_owned());
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
    // A folder in the CLI's place.
    let folder = home.0.join(".t3").join("bin").join("folder.cmd");
    std::fs::create_dir_all(&folder).unwrap();
    env.insert("T3CODE_CLI_PATH", folder.to_string_lossy().into_owned());
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
}

#[test]
fn without_a_t3_home_or_cli_there_is_no_executor() {
    let home = Home::new();
    let env = env_of(&home);
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
    let env = HashMap::from([("T3CODE_HOME", "relative/.t3".to_owned())]);
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
}

#[cfg(windows)]
#[test]
fn a_cli_that_windows_would_not_launch_is_refused() {
    let home = Home::new();
    let cli = fake(&home, "x");
    let other = cli.with_extension("ps1");
    std::fs::copy(&cli, &other).unwrap();
    let mut env = env_of(&home);
    env.insert("T3CODE_CLI_PATH", other.to_string_lossy().into_owned());
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
}

#[cfg(unix)]
#[test]
fn a_cli_that_is_not_executable_or_is_a_link_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let cli = fake(&home, "#!/bin/sh\nexit 0\n");
    let env = env_of(&home);
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let real = cli.with_file_name("real-t3");
    std::fs::rename(&cli, &real).unwrap();
    std::os::unix::fs::symlink(&real, &cli).unwrap();
    assert_eq!(resolve_cli(|key| env.get(key).cloned()), None);
}

// --- real spawns ------------------------------------------------------------

async fn run(cli: &std::path::Path, id: &str, timeout: Duration) -> Outcome {
    secret_in_this_process();
    send(
        cli,
        id,
        2,
        tokio::time::Instant::now() + LAUNCH_WINDOW,
        timeout,
        &CancellationToken::new(),
    )
    .await
}

#[tokio::test]
async fn the_fake_cli_gets_exactly_the_notice_on_stdin_and_the_id_in_argv() {
    let home = Home::new();
    let json = format!(
        r#"{{"threadId":"{ID}","messageId":"m-1","runId":"run-7","status":"running","delivery":"started"}}"#
    );
    let cli = fake(
        &home,
        &if cfg!(windows) {
            format!(
                "@echo off\r\nsetlocal DisableDelayedExpansion\r\n>\"%~dp0argv.txt\" echo(%*\r\n\
                 findstr \"^\" >\"%~dp0stdin.txt\"\r\nset >\"%~dp0env.txt\"\r\necho {json}\r\nexit /b 0\r\n"
            )
        } else {
            format!(
                "#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s\\n' \"$@\" > \"$d/argv.txt\"\n\
                 cat > \"$d/stdin.txt\"\nenv > \"$d/env.txt\"\nprintf '%s\\n' '{json}'\n"
            )
        },
    );
    let outcome = run(&cli, ID, Duration::from_secs(30)).await;
    assert_eq!(
        outcome,
        Outcome::Sent {
            run_id: Some("run-7".into())
        }
    );
    let bin = cli.parent().unwrap();
    let stdin = std::fs::read_to_string(bin.join("stdin.txt"))
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(stdin, format!("{}\n", notice(2)));
    let argv = std::fs::read_to_string(bin.join("argv.txt"))
        .unwrap()
        .replace("\r\n", "\n");
    if cfg!(windows) {
        assert_eq!(argv.trim_end(), format!("thread send --json {ID} -"));
    } else {
        assert_eq!(argv, format!("thread\nsend\n--json\n{ID}\n-\n"));
    }
    let env = std::fs::read_to_string(bin.join("env.txt")).unwrap();
    assert!(
        !env.lines()
            .any(|line| line.to_ascii_uppercase().starts_with("PSEUDOLIFE_")),
        "a PSEUDOLIFE_* variable reached the CLI"
    );
    assert!(!env.contains("fixture-bearer"));
}

#[tokio::test]
async fn a_refusal_on_stderr_is_read_through_the_pipe() {
    let home = Home::new();
    let cli = fake(
        &home,
        &if cfg!(windows) {
            format!(
                "@echo off\r\n>&2 echo Thread {ID} is archived and cannot receive messages.\r\nexit /b 1\r\n"
            )
        } else {
            format!(
                "#!/bin/sh\ncat >/dev/null\nprintf 'Thread %s is archived and cannot receive messages.\\n' '{ID}' >&2\nexit 1\n"
            )
        },
    );
    assert_eq!(
        run(&cli, ID, Duration::from_secs(30)).await,
        Outcome::Rejected("thread_archived")
    );
}

#[tokio::test]
async fn a_cli_that_overruns_its_timeout_is_killed_and_unknown() {
    let home = Home::new();
    let cli = fake(
        &home,
        if cfg!(windows) {
            "@echo off\r\nping -n 60 127.0.0.1 >nul\r\nexit /b 0\r\n"
        } else {
            "#!/bin/sh\nsleep 60\nexit 0\n"
        },
    );
    let started = std::time::Instant::now();
    assert_eq!(
        run(&cli, ID, Duration::from_secs(2)).await,
        Outcome::Unknown("timeout")
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the kill took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_late_launch_starts_nothing() {
    let home = Home::new();
    let cli = fake(&home, "x");
    let passed = tokio::time::Instant::now() - Duration::from_millis(1);
    assert_eq!(
        send(
            &cli,
            ID,
            1,
            passed,
            Duration::from_secs(30),
            &CancellationToken::new()
        )
        .await,
        Outcome::NotStarted(NotStarted::Late)
    );
}

/// Live probe 25 (spec §7): the executor, through the installed T3 CLI
/// (`resolve_cli` from this process's own environment), sends the notice to
/// the throwaway thread named by `PSEUDOLIFE_T3_PROBE_THREAD`, which the
/// prober creates and archives. Never run against a thread anyone uses.
/// The thread id stays in the environment, out of the tree and the logs.
#[tokio::test]
#[ignore = "live probe: needs a running T3 Code and a throwaway thread"]
async fn live_probe_the_installed_cli_sends_the_notice_to_the_named_thread() {
    let thread = std::env::var("PSEUDOLIFE_T3_PROBE_THREAD")
        .expect("set PSEUDOLIFE_T3_PROBE_THREAD to a throwaway thread's id");
    let cli = resolve_cli(|name| std::env::var(name).ok())
        .expect("an installed T3 CLI the executor accepts");
    let outcome = send(
        &cli,
        &thread,
        1,
        tokio::time::Instant::now() + LAUNCH_WINDOW,
        pseudolife_stdio::board::t3_exec::SEND_TIMEOUT,
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(outcome, Outcome::Sent { .. }),
        "{:?}",
        outcome.state()
    );
    println!(
        "probe 25: {} (id has %3A: {})",
        outcome.state(),
        thread.contains("%3A")
    );
}
