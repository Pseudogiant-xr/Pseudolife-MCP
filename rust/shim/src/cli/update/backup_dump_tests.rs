//! A failed pre-update dump says which failure it was and shows the end of
//! what it printed, with no secret in it (issue #1789). Each case drives
//! `dump_bank` through the update's Docker command seam.

use super::*;

const DSN_PASSWORD: &str = "dsn-Pa55word";
const PG_PASSWORD: &str = "container-Pa55word";

fn secrets() -> DumpSecrets {
    let daemon = json!({"Config": {"Env": [
        format!("PSEUDOLIFE_MCP_DATABASE_URL=postgresql://custom:{DSN_PASSWORD}@pseudolife-pg:5432/bank"),
    ]}});
    let postgres = json!({"Config": {"Env": [
        format!("POSTGRES_PASSWORD={PG_PASSWORD}"),
        "POSTGRES_USER=custom",
    ]}});
    DumpSecrets::of(&daemon, &postgres)
}

/// The refusal `dump_bank` returns when the dump exec answers as `probe`
/// does. Every other Docker call (the partial file's removal) succeeds.
fn refusal(probe: fn(&[String]) -> (i32, String)) -> String {
    let mut update = Update::new(Options::default());
    update.command_probe = Some(probe);
    let error = update
        .dump_bank(
            "fixture-pg",
            "/tmp/pl_backup-fixture.sql.gz",
            "5432",
            "custom",
            "dbname='bank'",
            &secrets(),
        )
        .expect_err("a failed dump is refused");
    assert_eq!(error.exit_code, 1);
    assert!(
        error.message.ends_with("nothing was deployed"),
        "{}",
        error.message
    );
    error.message
}

fn is_dump(args: &[String]) -> bool {
    args.first().is_some_and(|a| a == "exec") && args.iter().any(|a| a == "timeout")
}

#[test]
fn a_dump_that_exits_one_shows_its_own_error_and_no_timeout() {
    let message = refusal(|args| {
        if is_dump(args) {
            (
                1,
                "pg_dump: error: connection to server on socket \"/var/run/postgresql/.s.PGSQL.5432\" failed: FATAL:  role \"custom\" does not exist\n".into(),
            )
        } else {
            (0, String::new())
        }
    });
    assert!(
        message.contains("FATAL:  role \"custom\" does not exist"),
        "{message}"
    );
    assert!(message.contains("exit status 1"), "{message}");
    assert!(!message.to_lowercase().contains("time"), "{message}");
}

#[test]
fn a_dump_past_its_limit_says_it_ran_out_of_time_and_names_the_limit() {
    let message = refusal(|args| {
        if is_dump(args) {
            (124, String::new())
        } else {
            (0, String::new())
        }
    });
    assert!(
        message.contains("did not finish within its 3500-second limit"),
        "{message}"
    );
    assert!(!message.contains("not found"), "{message}");
    assert!(!message.contains("Its last output"), "{message}");
}

#[test]
fn a_forced_kill_names_both_the_limit_and_memory() {
    let message = refusal(|args| {
        if is_dump(args) {
            (137, String::new())
        } else {
            (0, String::new())
        }
    });
    assert!(message.contains("exit 137"), "{message}");
    assert!(message.contains("3500-second limit"), "{message}");
    assert!(message.contains("ran out of memory"), "{message}");
}

#[test]
fn a_missing_program_says_so_and_shows_which() {
    let message = refusal(|args| {
        if is_dump(args) {
            (
                127,
                "OCI runtime exec failed: exec failed: unable to start container process: exec: \"timeout\": executable file not found in $PATH: unknown\n".into(),
            )
        } else {
            (0, String::new())
        }
    });
    assert!(
        message.contains("was not found in the PostgreSQL container (exit 127)"),
        "{message}"
    );
    assert!(
        message.contains("exec: \"timeout\": executable file not found"),
        "{message}"
    );
}

#[test]
fn an_unrunnable_program_says_so() {
    let message = refusal(|args| {
        if is_dump(args) {
            (126, "sh: 1: pg_dump: Permission denied\n".into())
        } else {
            (0, String::new())
        }
    });
    assert!(message.contains("could not be run (exit 126)"), "{message}");
    assert!(message.contains("pg_dump: Permission denied"), "{message}");
}

#[test]
fn the_host_deadline_is_told_apart_from_the_dump_failing() {
    let message = refusal(|args| {
        if is_dump(args) {
            (1, "command timed out".into())
        } else {
            (0, String::new())
        }
    });
    assert!(message.contains("3600-second limit"), "{message}");
    assert!(!message.contains("exit status 1"), "{message}");
}

#[test]
fn no_password_from_the_dsn_the_container_or_the_output_is_echoed() {
    let message = refusal(|args| {
        if is_dump(args) {
            (
                1,
                format!(
                    "pg_dump: error: password authentication failed (tried {DSN_PASSWORD})\n\
                     connecting to postgresql://other:url-Pa55word@db.example.com/bank\n\
                     using password=keyword-Pa55word and PGPASSWORD={PG_PASSWORD}\n"
                ),
            )
        } else {
            (0, String::new())
        }
    });
    for secret in [
        DSN_PASSWORD,
        PG_PASSWORD,
        "url-Pa55word",
        "keyword-Pa55word",
        "Pa55word",
    ] {
        assert!(!message.contains(secret), "{secret} echoed: {message}");
    }
    assert!(
        message.contains("password authentication failed"),
        "{message}"
    );
    assert!(message.contains("***"), "{message}");
}

#[test]
fn only_the_last_lines_of_a_long_output_are_shown() {
    let message = refusal(|args| {
        if is_dump(args) {
            let lines: Vec<String> = (1..=40).map(|n| format!("pg_dump: line {n}")).collect();
            (1, lines.join("\n"))
        } else {
            (0, String::new())
        }
    });
    assert!(message.contains("pg_dump: line 40"), "{message}");
    assert!(message.contains("pg_dump: line 36"), "{message}");
    assert!(!message.contains("pg_dump: line 35"), "{message}");
}
