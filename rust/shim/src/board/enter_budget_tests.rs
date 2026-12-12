//! Registration on a slow disk (#2362): only network steps spend the
//! startup budget; each awaited local step has its own bound.
//!
//! In-crate, because the slow disk is the `#[cfg(test)]` hook in
//! `state::slow_disk`, which integration tests cannot reach.
use super::{Board, Mode, adapter::Adapter, identity, state};
use std::{sync::Arc, time::Duration};

#[path = "../../tests/board_fixture.rs"]
mod fixture;
use fixture::{Answer, BANK, Fixture, Home, adapter_config, options, runtime};

const CHILD: &str = "PSEUDOLIFE_BOARD_TEST_CHILD";

/// Run test `name` alone in a child process and return its stderr, which
/// the shim writes past the test harness's capture; `None` in the child.
fn child_stderr(name: &str) -> Option<String> {
    if std::env::var(CHILD).ok().as_deref() == Some(name) {
        return None;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("board::enter_budget_tests::{name}"),
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, name)
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    );
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("1 passed"),
        "the child ran no test: {stdout}"
    );
    Some(stderr)
}

fn digest_name() -> String {
    format!("{}.txt", identity::hex_hash(BANK))
}

/// A Codex board whose threads register through `thread_adapter`, the
/// per-thread entry a tool call takes (board.rs `thread_adapter`).
async fn codex_board(
    fixture: &Fixture,
    home: &Home,
    tune: impl FnOnce(&mut super::Options),
) -> Arc<Board> {
    let runtime = runtime(fixture, true);
    let mut options = options(&runtime, home, "1");
    tune(&mut options);
    Board::attach_options(runtime, options).await
}

async fn enter_thread(board: &Board) -> Result<Arc<Adapter>, String> {
    let snapshot = board.runtime.provider.snapshot().unwrap();
    board.thread_adapter(BANK, None, &snapshot).await
}

// T1 (P1): with 1.2 s per write, a fresh Codex thread's three writes (the
// state save, the digest and `.agent`) outlast the 3 s startup budget that
// once covered the whole entry, and an accepted registration was reported
// as "Board registration stopped (timeout)".
#[tokio::test]
async fn a_codex_thread_whose_local_writes_outlast_the_startup_budget_still_registers() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |_| {}).await;
    assert_eq!(board.options.timing.startup, Duration::from_secs(3));
    let delay = Duration::from_millis(1200);
    let _state = state::slow_disk::slow(&home.0.join("agents"), delay);
    let _digests = state::slow_disk::slow(&home.0.join("digests"), delay);
    let started = tokio::time::Instant::now();
    let adapter = enter_thread(&board)
        .await
        .unwrap_or_else(|hint| panic!("the accepted registration was dropped: {hint}"));
    // The writes really outlasted the startup budget.
    assert!(
        started.elapsed() > Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(fixture.count("/register"), 1);
    // Every local write was awaited before the entry returned (P2).
    let digest = board.config(Some(BANK), None).digest.unwrap();
    assert!(digest.exists() && digest.with_extension("agent").exists());
    assert!(board.config(Some(BANK), None).state.unwrap().exists());
    drop(adapter);
    board.close().await;
}

// T2 (point 3, group 1): a state save over its bound stops registration as
// a failed save does, naming the step and the file.
#[tokio::test]
async fn a_state_save_over_its_bound_stops_registration_naming_step_and_file() {
    let name = "a_state_save_over_its_bound_stops_registration_naming_step_and_file";
    if let Some(stderr) = child_stderr(name) {
        let line = stderr
            .lines()
            .find(|line| line.contains("Board registration stopped"))
            .unwrap_or_else(|| panic!("no stop line: {stderr}"));
        assert!(
            line.contains("Board registration stopped at saving the private state (state_unavailable): writing "),
            "{line}"
        );
        assert!(
            line.contains("took over 0.5 s; check that disk, then restart the session."),
            "{line}"
        );
        assert!(line.contains("pseudolife-board-"), "the file: {line}");
        assert!(
            !stderr.contains("registered after a startup delay"),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let mut options = options(&runtime, &home, "1");
    options.timing.local_step = Duration::from_millis(500); // fix-only
    let _state = state::slow_disk::slow(&home.0.join("agents"), Duration::from_millis(1500));
    let board = Board::attach_options(runtime, options).await;
    assert!(
        !matches!(board.status.lock().await.mode, Mode::Adapter(_)),
        "registered although its state save outlasted the bound"
    );
    assert!(fixture.count("/register") == 1 && fixture.count("/attach") == 0);
    board.close().await;
}

// T3 (point 3, group 2): a digest or `.agent` write over its bound does not
// stop a registration the daemon accepted; it is reported once and written
// again on the next update, as a failed write is.
#[tokio::test]
async fn a_digest_write_over_its_bound_is_reported_once_and_retried() {
    let name = "a_digest_write_over_its_bound_is_reported_once_and_retried";
    if let Some(stderr) = child_stderr(name) {
        let digest = digest_name();
        let agent = digest.replace(".txt", ".agent");
        for file in [&digest, &agent] {
            let lines = stderr
                .lines()
                .filter(|line| line.contains(&format!("{file} took over 0.5 s")))
                .count();
            assert_eq!(lines, 1, "{file}: {stderr}");
        }
        assert!(!stderr.contains("Board registration stopped"), "{stderr}");
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |options| {
        options.timing.local_step = Duration::from_millis(500); // fix-only
    })
    .await;
    let _digests = state::slow_disk::slow(&home.0.join("digests"), Duration::from_millis(1500));
    let adapter = enter_thread(&board)
        .await
        .unwrap_or_else(|hint| panic!("the accepted registration was dropped: {hint}"));
    let digest = board.config(Some(BANK), None).digest.unwrap();
    // The next update writes both again, as after a failed write; it is
    // over its bound too, and not reported a second time.
    adapter.heartbeat().await.unwrap();
    state::drain(&digest).await;
    assert_eq!(state::slow_disk::writes(&digest), 2);
    assert_eq!(state::slow_disk::writes(&digest.with_extension("agent")), 2);
    drop(adapter);
    board.close().await;
}

// T4 (point 4): a thread's entry cancelled by close while its digest writes
// run leaves no write to land after close.
#[tokio::test]
async fn close_drains_the_digest_writes_of_a_cancelled_entry() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |_| {}).await;
    let _digests = state::slow_disk::slow(&home.0.join("digests"), Duration::from_millis(1000));
    let entering = tokio::spawn({
        let board = board.clone();
        async move { enter_thread(&board).await.map(|_| ()) }
    });
    fixture
        .wait_within("/attach", 1, Duration::from_secs(5))
        .await;
    // Close inside the digest write that follows the attach reply.
    let digest = board.config(Some(BANK), None).digest.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while state::slow_disk::writes(&digest) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the digest write never started");
    board.close().await;
    let listing = || {
        let mut files = std::fs::read_dir(home.0.join("digests"))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| {
                        (
                            entry.file_name().to_string_lossy().into_owned(),
                            std::fs::read(entry.path()).ok(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        files.sort();
        files
    };
    let closed = listing();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(listing(), closed, "a digest-path write landed after close");
    assert!(entering.await.unwrap().is_err());
}

// T5 (item B): the delivery restored line is printed with the clear that
// `deliver_hint` reads, so a close right after it cannot drop the line
// while the re-attach's writes run.
#[tokio::test]
async fn close_right_after_delivery_is_restored_keeps_the_restored_line() {
    let name = "close_right_after_delivery_is_restored_keeps_the_restored_line";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("live coordination delivery unavailable; retrying"),
            "{stderr}"
        );
        assert!(
            stderr.contains("live coordination delivery restored"),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = Adapter::enter(adapter_config(&fixture, &home))
        .await
        .unwrap();
    let _slow = state::slow_disk::slow(&home.0, Duration::from_millis(1500));
    let attaches = fixture.count("/attach");
    // One unreadable bank check degrades delivery; the renew loop's
    // re-attach (after a 1 s backoff) gets a reply whose digest differs,
    // so its update writes the digest on the slow disk.
    fixture.answer("context", Answer::text(200, b"<html>proxy</html>"));
    fixture.answer(
        "attach",
        Answer::json(
            200,
            serde_json::json!({"generation":1,"pending_count":2,"pending_preview":[]}),
        ),
    );
    assert!(!adapter.downgrade_to_pull().await);
    let hint = adapter.deliver_hint().await.unwrap_or_default();
    assert!(hint.contains("degraded"), "{hint}");
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if fixture.count("/attach") > attaches && adapter.deliver_hint().await.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("background delivery was not restored");
    adapter.close().await;
}

// T6: a registration stopped on a network deadline names the step it was
// in and the next step, in its own arm of the stop line; the hint the call
// gets is unchanged.
#[tokio::test]
async fn a_network_timeout_names_the_step_the_daemon_did_not_answer() {
    let name = "a_network_timeout_names_the_step_the_daemon_did_not_answer";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("pseudolife-mcp: coordination unavailable; memory proxy remains active. Board registration stopped: the daemon did not answer attach within 1 s; check it is reachable (pseudolife-mcp status), then restart the session."),
            "{stderr}"
        );
        assert!(
            !stderr.contains("Check the daemon's coordination setting"),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |options| {
        options.timing.startup = Duration::from_secs(1);
    })
    .await;
    fixture.answer(
        "attach",
        Answer::json(
            200,
            serde_json::json!({"generation":1,"pending_count":1,"pending_preview":[]}),
        )
        .delayed(Duration::from_secs(2)),
    );
    let hint = enter_thread(&board).await.err().unwrap();
    assert_eq!(
        hint,
        "Coordination: identity attachment timed out (timeout); saved state was preserved. Retry when the bank responds."
    );
    board.close().await;
}
