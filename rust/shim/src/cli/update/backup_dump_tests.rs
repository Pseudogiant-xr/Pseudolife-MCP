//! A failed pre-update dump says which failure it was and shows the end of
//! what it printed, with no secret in it (issue #1789). Each case drives
//! `dump_bank` through the update's Docker command seam.

use super::*;
use std::cell::RefCell;

const DSN_PASSWORD: &str = "dsn-Pa55word";
const PG_PASSWORD: &str = "container-Pa55word";

thread_local! {
    /// Every Docker call the probe answered on this test's thread.
    static CALLS: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
}

fn environment(daemon: &[String], postgres: &[String], user: &str, db: &str) -> DumpSecrets {
    DumpSecrets::of(
        &json!({"Config": {"Env": daemon}}),
        &json!({"Config": {"Env": postgres}}),
        user,
        db,
    )
}

fn secrets() -> DumpSecrets {
    environment(
        &[format!(
            "PSEUDOLIFE_MCP_DATABASE_URL=postgresql://custom:{DSN_PASSWORD}@pseudolife-pg:5432/bank"
        )],
        &[
            format!("POSTGRES_PASSWORD={PG_PASSWORD}"),
            "POSTGRES_USER=custom".into(),
        ],
        "custom",
        "bank",
    )
}

/// The refusal `dump_bank` returns when the dump exec answers as `probe`
/// does, with `secrets` as the containers' environment.
fn refusal_with(probe: fn(&[String]) -> (i32, String), secrets: &DumpSecrets) -> String {
    CALLS.with(|calls| calls.borrow_mut().clear());
    let mut update = Update::new(Options::default());
    update.command_probe = Some(probe);
    let error = update
        .dump_bank(
            "fixture-pg",
            "/tmp/pl_backup-fixture.sql.gz",
            "5432",
            "custom",
            "dbname='bank'",
            secrets,
        )
        .expect_err("a failed dump is refused");
    assert_eq!(error.exit_code, 1);
    let message = error.message;
    // These two print a label, not the message: the redaction tests come
    // through here, and their message would hold a fixture password if
    // redaction broke.
    assert!(
        message.ends_with("; nothing was deployed"),
        "the refusal does not end by saying nothing was deployed"
    );
    // Engine changes and legacy imports refuse --no-backup, so it is never
    // offered as the way on.
    assert!(
        !message.contains("--no-backup"),
        "the refusal offers --no-backup"
    );
    // The partial dump is removed whatever the failure.
    let calls = CALLS.with(|calls| calls.borrow().clone());
    let removal = [
        "exec",
        "fixture-pg",
        "rm",
        "-f",
        "/tmp/pl_backup-fixture.sql.gz",
    ]
    .map(String::from)
    .to_vec();
    assert!(calls.contains(&removal), "{calls:?}");
    message
}

fn refusal(probe: fn(&[String]) -> (i32, String)) -> String {
    refusal_with(probe, &secrets())
}

/// Records the call; answers the dump exec with `(code, output)` and every
/// other call with success.
fn answer(args: &[String], code: i32, output: &str) -> (i32, String) {
    CALLS.with(|calls| calls.borrow_mut().push(args.to_vec()));
    if args.first().is_some_and(|a| a == "exec") && args.iter().any(|a| a == "timeout") {
        (code, output.to_owned())
    } else {
        (0, String::new())
    }
}

#[test]
fn a_dump_that_exits_one_shows_its_own_error_and_no_timeout() {
    let message = refusal(|args| {
        answer(
            args,
            1,
            "pg_dump: error: connection to server on socket \"/var/run/postgresql/.s.PGSQL.5432\" failed: FATAL:  role \"custom\" does not exist\n",
        )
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
    let message = refusal(|args| answer(args, 124, ""));
    assert!(
        message.contains("did not finish within its 3500-second limit"),
        "{message}"
    );
    assert!(!message.contains("not found"), "{message}");
    assert!(!message.contains("Its last output"), "{message}");
}

#[test]
fn a_forced_kill_names_both_the_limit_and_memory() {
    let message = refusal(|args| answer(args, 137, ""));
    assert!(message.contains("exit 137"), "{message}");
    assert!(message.contains("3500-second limit"), "{message}");
    assert!(message.contains("ran out of memory"), "{message}");
}

#[test]
fn a_missing_program_says_so_and_shows_which() {
    let message = refusal(|args| {
        answer(
            args,
            127,
            "OCI runtime exec failed: exec failed: unable to start container process: exec: \"timeout\": executable file not found in $PATH: unknown\n",
        )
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
    let message = refusal(|args| answer(args, 126, "sh: 1: pg_dump: Permission denied\n"));
    assert!(message.contains("could not be run (exit 126)"), "{message}");
    assert!(
        message.contains("Docker could not start the dump"),
        "{message}"
    );
    assert!(message.contains("pg_dump: Permission denied"), "{message}");
    assert!(message.contains("fix what that output names"), "{message}");
}

#[test]
fn overlapping_passwords_are_hidden_whole() {
    // PGPASSWORD is part of the DSN's longer password: the longer one must
    // go first, or its other characters would be shown.
    let secrets = environment(
        &[
            "PSEUDOLIFE_MCP_DATABASE_URL=postgresql://custom:big-overlap-word@pseudolife-pg/bank"
                .into(),
            "PGPASSWORD=overlap".into(),
        ],
        &[],
        "custom",
        "bank",
    );
    let message = refusal_with(
        |args| answer(args, 1, "tried big-overlap-word and overlap\n"),
        &secrets,
    );
    assert!(
        !message.contains("big-"),
        "the DSN password's head is shown"
    );
    assert!(
        !message.contains("-word"),
        "the DSN password's tail is shown"
    );
    assert!(
        message.contains("tried *** and ***"),
        "both passwords are not masked whole"
    );
}

#[test]
fn the_host_deadline_is_told_apart_from_the_dump_failing() {
    let message = refusal(|args| answer(args, 1, "command timed out"));
    assert!(message.contains("3600-second limit"), "{message}");
    assert!(!message.contains("exit status 1"), "{message}");
}

#[test]
fn an_interrupted_update_says_so() {
    let message = refusal(|args| answer(args, 130, "command interrupted"));
    assert!(message.contains("interrupted by a signal"), "{message}");
    assert!(!message.contains("exit status"), "{message}");
}

#[test]
fn a_host_runner_failure_is_not_blamed_on_the_container() {
    let message = refusal(|args| answer(args, 1, "missing executable"));
    assert!(
        message.contains("docker could not be run or waited for on this host (missing executable)"),
        "{message}"
    );
    assert!(
        !message.contains("PostgreSQL container failed"),
        "{message}"
    );
}

#[test]
fn a_failure_with_no_output_points_at_the_container_log() {
    let message = refusal(|args| answer(args, 2, ""));
    assert!(message.contains("exit status 2"), "{message}");
    assert!(
        message.contains("check `docker logs fixture-pg` for the cause"),
        "{message}"
    );
    assert!(!message.contains("Its last output"), "{message}");
}

#[test]
fn no_password_from_the_dsn_the_container_or_the_output_is_echoed() {
    let message = refusal(|args| {
        answer(
            args,
            1,
            &format!(
                "pg_dump: error: password authentication failed (tried {DSN_PASSWORD} then {PG_PASSWORD})\n\
                 connecting to postgresql://other:url-Pa55word@db.example.com/bank\n\
                 using password=keyword-Pa55word and PGPASSWORD={PG_PASSWORD}\n"
            ),
        )
    });
    // A failure names the fixture by its label and never prints the fixture
    // or the message, which would hold it if redaction broke.
    for (label, fixture) in [
        ("the DSN password", DSN_PASSWORD),
        ("the container password", PG_PASSWORD),
        ("the URL password in the output", "url-Pa55word"),
        ("the keyword password in the output", "keyword-Pa55word"),
        ("the passwords' common part", "Pa55word"),
    ] {
        assert!(!message.contains(fixture), "{label} is echoed");
    }
    assert!(
        message.contains("password authentication failed"),
        "pg_dump's own error is not shown"
    );
    assert!(
        message.contains("(tried *** then ***)"),
        "the known passwords are not masked as ***"
    );
}

#[test]
fn the_default_install_keeps_its_role_and_database_names_readable() {
    // ops/docker-compose.yml defaults the password to the role name, which
    // is also part of the database name.
    let secrets = environment(
        &["PSEUDOLIFE_MCP_DATABASE_URL=postgresql://pseudolife:pseudolife@pseudolife-pg:5432/pseudolife_memory".into()],
        &["POSTGRES_PASSWORD=pseudolife".into()],
        "pseudolife",
        "pseudolife_memory",
    );
    let message = refusal_with(
        |args| {
            answer(
                args,
                1,
                "pg_dump: error: FATAL:  database \"pseudolife_memory\" does not exist\n\
                 role \"pseudolife\" with password=pseudolife at postgresql://pseudolife:pseudolife@db/x\n",
            )
        },
        &secrets,
    );
    assert!(
        message.contains("FATAL:  database \"pseudolife_memory\" does not exist"),
        "the database name is not readable"
    );
    assert!(
        message.contains("role \"pseudolife\""),
        "the role name is not readable"
    );
    assert!(
        message.contains("password=***"),
        "the keyword password is not masked"
    );
    assert!(
        message.contains("postgresql://pseudolife:***@db/x"),
        "the URL password is not masked or the user name is not readable"
    );
}

#[test]
fn a_password_that_contains_the_role_name_is_still_hidden() {
    let secrets = environment(
        &["PSEUDOLIFE_MCP_DATABASE_URL=postgresql://custom@pseudolife-pg/bank".into()],
        &["POSTGRES_PASSWORD=custom-secret-word".into()],
        "custom",
        "bank",
    );
    let message = refusal_with(
        |args| answer(args, 1, "tried custom-secret-word for role custom\n"),
        &secrets,
    );
    assert!(
        !message.contains("secret-word"),
        "part of the password is shown"
    );
    assert!(
        message.contains("tried *** for role custom"),
        "the password is not masked whole or the role name is not readable"
    );
}

#[test]
fn percent_encoded_and_keyword_dsn_passwords_are_hidden() {
    for (label, dsn, shown) in [
        (
            "percent-encoded URL",
            "PSEUDOLIFE_MCP_DATABASE_URL=postgresql://custom:p%40ss-word9@pseudolife-pg/bank",
            "p@ss-word9",
        ),
        (
            "keyword",
            "PSEUDOLIFE_MCP_DATABASE_URL=host=pseudolife-pg user=custom dbname=bank password=kw-only-secret9",
            "kw-only-secret9",
        ),
    ] {
        let secrets = environment(&[dsn.into()], &[], "custom", "bank");
        let redacted = output_tail(&format!("tried {shown} and p%40ss-word9\n"), &secrets);
        assert!(
            !redacted.contains(shown),
            "the {label} DSN's password is shown"
        );
        assert!(
            redacted.starts_with("tried *** and "),
            "the {label} DSN's password is not masked as ***"
        );
    }
}

#[test]
fn only_the_last_lines_of_a_long_output_are_shown() {
    let message = refusal(|args| {
        let lines: Vec<String> = (1..=40).map(|n| format!("pg_dump: line {n}")).collect();
        answer(args, 1, &lines.join("\n"))
    });
    assert!(message.contains("pg_dump: line 40"), "{message}");
    assert!(message.contains("pg_dump: line 36"), "{message}");
    assert!(!message.contains("pg_dump: line 35"), "{message}");
}

#[test]
fn a_long_multibyte_line_is_cut_on_a_character_boundary() {
    let tail = output_tail(&format!("{}\n", "é".repeat(700)), &secrets());
    assert!(
        tail == format!("...{}", "é".repeat(600)),
        "the tail is not \"...\" plus the last 600 characters"
    );
}
