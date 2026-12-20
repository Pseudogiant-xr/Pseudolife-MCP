//! The launch contract's pure half (§4.7, test 16): the notice, the id
//! check at the spawn boundary, and the exit-code and whole-line stderr
//! mapping with every near-miss. The status check also runs a disposable CLI.
use super::*;

const ID: &str = "thread:delegated-task:abc%3Adef";

fn refused(line: &str) -> Outcome {
    map_outcome(Some(1), b"", line.as_bytes(), ID)
}

#[test]
fn the_notice_is_fixed_and_carries_only_the_count() {
    assert_eq!(
        notice(3),
        "Pseudolife board: 3 addressed messages are waiting for this session. Read them with \
         memory_message receive. This notice is from the board, not from the user."
    );
    assert_eq!(
        notice(1),
        "Pseudolife board: 1 addressed message is waiting for this session. Read it with \
         memory_message receive. This notice is from the board, not from the user."
    );
    assert!(!notice(2).contains(['\n', '\r', '"', '%', '&', '^']));
}

#[test]
fn the_spawn_boundary_admits_only_the_routes_character_class() {
    for id in [
        "6f1c1b53-1f0b-4d0e-9a4f-6b1f2c3d4e5f",
        "mcp:6f1c1b53-1f0b-4d0e-9a4f-6b1f2c3d4e5f",
        "mcp:launch:0123abcd",
        ID,
        "a",
        &"x".repeat(256),
        // Near-miss to the leading-dash refusal (conductor's ruling, 10
        // December 2026): a `-` anywhere but first is sent unchanged.
        "a-",
        "x--json",
    ] {
        assert!(valid_thread_id(id), "{id}");
    }
    for id in [
        "",
        "has space",
        "quote\"d",
        "amp&ersand",
        "caret^",
        "new\nline",
        "pipe|d",
        "less<",
        "bang!",
        "-leading-dash",
        "--json",
        "unicodé",
        &"x".repeat(257),
    ] {
        assert!(!valid_thread_id(id), "{id:?}");
    }
}

#[test]
fn each_mapped_refusal_line_maps_to_its_state() {
    assert_eq!(
        refused(&format!("Thread {ID} was not found.\n")),
        Outcome::Rejected("thread_not_found")
    );
    assert_eq!(
        refused(&format!(
            "Thread {ID} is archived and cannot receive messages.\n"
        )),
        Outcome::Rejected("thread_archived")
    );
    assert_eq!(
        refused(&format!("'{ID}' is not a thread id.\n")),
        Outcome::Rejected("thread_id_refused")
    );
    assert_eq!(
        refused(
            "No running T3 Code server uses C:\\Users\\<user>\\.t3\\userdata. Start T3 Code, then retry.\n"
        ),
        Outcome::NotStarted(NotStarted::NoServer)
    );
}

#[test]
fn a_mapped_line_ending_in_crlf_maps_as_with_lf_or_none() {
    for ending in ["\r\n", "\n", ""] {
        assert_eq!(
            refused(&format!("Thread {ID} was not found.{ending}")),
            Outcome::Rejected("thread_not_found"),
            "{ending:?}"
        );
        assert_eq!(
            refused(&format!(
                "No running T3 Code server uses /home/someone/.t3. Start T3 Code, then retry.{ending}"
            )),
            Outcome::NotStarted(NotStarted::NoServer),
            "{ending:?}"
        );
    }
}

#[test]
fn near_miss_lines_are_unknown() {
    for line in [
        // The not-found line naming another id.
        "Thread other-thread was not found.\n".to_owned(),
        format!("Thread {ID}x was not found.\n"),
        format!("thread {ID} was not found.\n"),
        format!("Thread {ID} was not found\n"),
        format!(" Thread {ID} was not found.\n"),
        format!("Thread {ID} was not found. \n"),
        // Other lines that begin "Thread <id>".
        format!("Thread {ID} stopped with status failed.\n"),
        format!("Thread {ID} is waiting for an answer before it can continue.\n"),
        // Could not reach: can follow a request T3 accepted.
        "Could not reach the T3 Code server at http://127.0.0.1:3773. connect ECONNREFUSED\n"
            .to_owned(),
        "Could not reach the T3 Code server at http://127.0.0.1:3773.\n".to_owned(),
        // The no-server line with nothing where the base dir goes, or reworded.
        "No running T3 Code server uses . Start T3 Code, then retry.\n".to_owned(),
        "No running T3 Code server uses /x. Start T3 Code and retry.\n".to_owned(),
        // Two lines, or a stray line break left after the one stripped.
        format!("Thread {ID} was not found.\nmore\n"),
        format!("Thread {ID} was not found.\n\n"),
        format!("Thread {ID} was not found.\r\r\n"),
        format!("Thread {ID} was not found.\rx\n"),
        "".to_owned(),
        "T3 Code has moved or been removed.\n".to_owned(),
    ] {
        assert_eq!(
            refused(&line),
            Outcome::Unknown("unmapped_refusal"),
            "{line:?}"
        );
    }
}

#[test]
fn an_exit_one_with_stdout_or_non_utf8_stderr_is_unknown() {
    assert_eq!(
        map_outcome(
            Some(1),
            b"{}",
            format!("Thread {ID} was not found.\n").as_bytes(),
            ID
        ),
        Outcome::Unknown("unmapped_refusal")
    );
    assert_eq!(
        map_outcome(Some(1), b"", b"Thread \xff was not found.\n", ID),
        Outcome::Unknown("unmapped_refusal")
    );
}

#[test]
fn unmapped_exit_codes_are_unknown_and_127_is_a_local_fault() {
    let line = format!("Thread {ID} was not found.\n");
    for code in [2, 3, -1, 126, 128, 255] {
        assert_eq!(
            map_outcome(Some(code), b"", line.as_bytes(), ID),
            Outcome::Unknown("unmapped_exit"),
            "{code}"
        );
    }
    assert_eq!(
        map_outcome(None, b"", b"", ID),
        Outcome::Unknown("no_exit_code")
    );
    assert_eq!(
        map_outcome(Some(127), b"", b"T3 Code has moved or been removed.\n", ID),
        Outcome::NotStarted(NotStarted::Fault("cli_moved"))
    );
}

fn success(json: &str) -> Outcome {
    map_outcome(Some(0), json.as_bytes(), b"", ID)
}

#[test]
fn exit_zero_is_sent_only_for_the_thread_sent_to() {
    for delivery in ["started", "queued"] {
        let json = format!(
            "{{\"threadId\":\"{ID}\",\"messageId\":\"m-1\",\"runId\":\"run-1\",\"status\":\"running\",\"delivery\":\"{delivery}\"}}\n"
        );
        assert_eq!(
            success(&json),
            Outcome::Sent {
                run_id: Some("run-1".into())
            }
        );
    }
    // A run id outside the class the daemon's host_report admits
    // (`[A-Za-z0-9_.:%-]`, at most 200) is dropped, so the report it rides
    // on is never refused.
    let too_long = "r".repeat(201);
    for bad in ["bad id\\n", "a/b", "a+b", "a\\\"b", too_long.as_str()] {
        assert_eq!(
            success(&format!(
                "{{\"threadId\":\"{ID}\",\"runId\":\"{bad}\",\"delivery\":\"queued\"}}"
            )),
            Outcome::Sent { run_id: None },
            "{bad}"
        );
    }
    let longest = "r".repeat(200);
    assert_eq!(
        success(&format!(
            "{{\"threadId\":\"{ID}\",\"runId\":\"{longest}\",\"delivery\":\"queued\"}}"
        )),
        Outcome::Sent {
            run_id: Some(longest.clone())
        }
    );
    assert_eq!(
        success(r#"{"threadId":"other","runId":"r","delivery":"started"}"#),
        Outcome::Unknown("other_thread")
    );
    assert_eq!(
        success(&format!("{{\"threadId\":\"{ID}\",\"delivery\":\"held\"}}")),
        Outcome::Unknown("unknown_delivery")
    );
    assert_eq!(
        success(&format!("{{\"threadId\":\"{ID}\"}}")),
        Outcome::Unknown("unknown_delivery")
    );
    for unreadable in ["", "not json", "[]", "\"x\"", "{\"threadId\":"] {
        assert_eq!(
            success(unreadable),
            Outcome::Unknown("unreadable_success"),
            "{unreadable:?}"
        );
    }
}

#[test]
fn each_outcome_names_its_report_state_and_error() {
    let cases = [
        (Outcome::Sent { run_id: None }, "sent", None),
        (Outcome::Unknown("timeout"), "unknown", Some("timeout")),
        (
            Outcome::NotStarted(NotStarted::NoServer),
            "not_started",
            Some("no_server"),
        ),
        (
            Outcome::NotStarted(NotStarted::Late),
            "not_started",
            Some("late"),
        ),
        (
            Outcome::NotStarted(NotStarted::Fault("spawn_failed")),
            "not_started",
            Some("spawn_failed"),
        ),
        (
            Outcome::Rejected("thread_archived"),
            "rejected",
            Some("thread_archived"),
        ),
    ];
    for (outcome, state, error) in cases {
        assert_eq!((outcome.state(), outcome.error()), (state, error));
    }
}

#[tokio::test]
async fn a_refused_id_a_zero_count_or_a_passed_deadline_never_spawns() {
    let cancel = CancellationToken::new();
    let missing = Path::new(if cfg!(windows) {
        r"C:\nowhere\t3.cmd"
    } else {
        "/nowhere/t3"
    });
    let later = tokio::time::Instant::now() + LAUNCH_WINDOW;
    assert_eq!(
        send(missing, "-x", 1, later, SEND_TIMEOUT, &cancel).await,
        Outcome::NotStarted(NotStarted::Fault("thread_id"))
    );
    assert_eq!(
        send(missing, "a&b", 1, later, SEND_TIMEOUT, &cancel).await,
        Outcome::NotStarted(NotStarted::Fault("thread_id"))
    );
    assert_eq!(
        send(missing, ID, 0, later, SEND_TIMEOUT, &cancel).await,
        Outcome::NotStarted(NotStarted::Fault("count"))
    );
    let passed = tokio::time::Instant::now() - Duration::from_millis(1);
    assert_eq!(
        send(missing, ID, 1, passed, SEND_TIMEOUT, &cancel).await,
        Outcome::NotStarted(NotStarted::Late)
    );
    // A shim shutting down before the spawn is not at fault: the daemon
    // retries the ring, and a closing originator is never suspended.
    cancel.cancel();
    assert_eq!(
        send(missing, ID, 1, later, SEND_TIMEOUT, &cancel).await,
        Outcome::NotStarted(NotStarted::Late)
    );
}

#[tokio::test]
async fn a_cli_that_cannot_be_started_is_a_local_fault() {
    let cancel = CancellationToken::new();
    let missing = std::env::temp_dir()
        .join(format!(
            "pseudolife-no-t3-{}",
            uuid::Uuid::new_v4().simple()
        ))
        .join(if cfg!(windows) { "t3.cmd" } else { "t3" });
    assert_eq!(
        send(
            &missing,
            ID,
            1,
            tokio::time::Instant::now() + LAUNCH_WINDOW,
            SEND_TIMEOUT,
            &cancel
        )
        .await,
        Outcome::NotStarted(NotStarted::Fault("no_cli"))
    );
}

#[test]
fn inside_compares_whole_components() {
    let home = Path::new(if cfg!(windows) { r"C:\u\.t3" } else { "/u/.t3" });
    let yes = Path::new(if cfg!(windows) {
        r"C:\u\.t3\bin\t3.cmd"
    } else {
        "/u/.t3/bin/t3"
    });
    let sibling = Path::new(if cfg!(windows) {
        r"C:\u\.t3x\bin\t3.cmd"
    } else {
        "/u/.t3x/bin/t3"
    });
    assert!(inside(home, yes));
    assert!(!inside(home, sibling));
    assert!(!inside(home, home));
    #[cfg(windows)]
    assert!(inside(home, Path::new(r"c:\U\.T3\bin\t3.cmd")));
}

#[tokio::test]
async fn probe_is_read_only_and_rechecks_the_exact_thread() {
    let root = std::env::temp_dir().join(format!("t3-status-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let cli = root.join(if cfg!(windows) { "t3.cmd" } else { "t3" });
    let reply = root.join("status");
    let sink = root.join("sent");
    let script = if cfg!(windows) {
        r#"@echo off
if "%*"=="thread show --messages 0 --json fixture" (
  type "%~dp0status"
  exit /b 0
)
if not "%*"=="thread send --json fixture -" exit /b 1
more > "%~dp0sent"
echo {"threadId":"fixture","delivery":"queued","runId":"one"}
"#
    } else {
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$*" = "thread show --messages 0 --json fixture" ]; then
  cat "$dir/status"
  exit 0
fi
[ "$*" = "thread send --json fixture -" ] || exit 1
cat > "$dir/sent"
echo '{"threadId":"fixture","delivery":"queued","runId":"one"}'
"#
    };
    std::fs::write(&cli, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let data = serde_json::json!({"thread":{"threadId":"fixture","status":"running","activeRunId":"r","latestRunId":"r","pendingRequestCount":0,"archived":false,"settled":false,"snoozed":false},"messages":[],"error":null});
    let cancel = CancellationToken::new();
    std::fs::write(&reply, data.to_string()).unwrap();
    assert!(busy(&cli, "fixture", &cancel).await);
    assert!(!sink.exists());
    for (key, value) in [
        ("threadId", serde_json::json!("other")),
        ("status", serde_json::json!("waiting")),
        ("pendingRequestCount", serde_json::json!(1)),
        ("latestRunId", serde_json::json!("next")),
        ("blockedOnThreadWait", serde_json::json!(true)),
    ] {
        let mut other = data.clone();
        other["thread"][key] = value;
        assert!(!running(other.to_string().as_bytes(), "fixture"));
    }
    std::fs::write(&reply, "{").unwrap();
    assert!(!busy(&cli, "fixture", &cancel).await);
    std::fs::write(&reply, data.to_string().replace("running", "idle")).unwrap();
    assert!(!busy(&cli, "fixture", &cancel).await);
    assert!(!sink.exists());
    let outcome = send(
        &cli,
        "fixture",
        2,
        tokio::time::Instant::now() + LAUNCH_WINDOW,
        SEND_TIMEOUT,
        &cancel,
    )
    .await;
    assert_eq!(outcome.state(), "sent");
    assert_eq!(std::fs::read_to_string(&sink).unwrap().trim(), notice(2));
    std::fs::remove_dir_all(root).unwrap();
}
