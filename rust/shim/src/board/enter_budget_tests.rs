//! Registration on a slow disk (#2362): only network steps spend the
//! startup budget; each awaited local step has its own bound.
//!
//! In-crate, because the slow disk is the `#[cfg(test)]` hook in
//! `state::slow_disk`, which integration tests cannot reach.
use super::{
    Board, Mode,
    adapter::{Adapter, Failure},
    identity, state,
};
use serde_json::json;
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

/// `Adapter::enter_within` with no start total, as a Codex thread enters.
async fn enter_within(
    config: super::adapter::Config,
    network: Duration,
    local: Duration,
) -> Result<Arc<Adapter>, Failure> {
    Adapter::enter_within(config, network, local, None).await
}

/// A job that holds `path`'s queue for `delay`, as a write on a disk that
/// slow would; it runs whether or not anything waits for it.
fn hold_queue(path: &std::path::Path, delay: Duration) {
    drop(state::offload(path, move || {
        std::thread::sleep(delay);
        Ok(())
    }));
}

/// Queue a job on `path` that runs `then` only once released. Returns its
/// future, a receiver that resolves once the job is running (so it holds the
/// queue), and the release: sending on it or dropping it lets the job end.
fn gated_job<T: Send + 'static>(
    path: &std::path::Path,
    then: impl FnOnce() -> T + Send + 'static,
) -> (
    impl std::future::Future<Output = Result<T, &'static str>>,
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (running, started) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let job = state::offload(path, move || {
        let _ = running.send(());
        let _ = gate.recv();
        Ok(then())
    });
    (job, started, release)
}

/// The lines of `stderr` that contain `text`.
fn lines_with(stderr: &str, text: &str) -> usize {
    stderr.lines().filter(|line| line.contains(text)).count()
}

/// Wait until the session start has left `Mode::Pending`, at most `budget`.
async fn settled(board: &Board, budget: Duration) -> bool {
    tokio::time::timeout(budget, async {
        loop {
            if matches!(board.status.lock().await.mode, Mode::Adapter(_)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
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
// stop a registration the daemon accepted; it is reported once for the
// digest's queue (`.agent` waits behind the same slow write) and written
// again on the next update, as a failed write is.
#[tokio::test]
async fn a_digest_write_over_its_bound_is_reported_once_and_retried() {
    let name = "a_digest_write_over_its_bound_is_reported_once_and_retried";
    if let Some(stderr) = child_stderr(name) {
        let digest = digest_name();
        assert_eq!(
            lines_with(&stderr, &format!("{digest} took over 0.5 s")),
            1,
            "{stderr}"
        );
        assert_eq!(
            lines_with(&stderr, "pseudolife-mcp: writing"),
            1,
            "{stderr}"
        );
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
    // Both writes have landed, so only their unrecorded success can make
    // the next update write them again, as after a failed write; it is over
    // its bound too, and not reported a second time.
    state::drain(&digest).await;
    assert!(digest.exists() && digest.with_extension("agent").exists());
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

// T6 (F5): a registration stopped on a network deadline names the request
// the daemon did not answer and the whole budget, in its own arm of the
// stop line; the hint the call gets is unchanged.
#[tokio::test]
async fn a_network_timeout_names_the_step_the_daemon_did_not_answer() {
    let name = "a_network_timeout_names_the_step_the_daemon_did_not_answer";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("pseudolife-mcp: coordination unavailable; memory proxy remains active. Board registration stopped: the daemon did not answer the attach request within the 1 s registration budget; check it is reachable (pseudolife-mcp status), then restart the session."),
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

// F5: the request that ran out of the deadline is named even when it is
// not the step's own (the bank check before attach, with only the rest of
// the budget left).
#[tokio::test]
async fn a_network_timeout_names_the_request_in_flight() {
    let name = "a_network_timeout_names_the_request_in_flight";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("Board registration stopped: the daemon did not answer the context request within the 1 s registration budget;"),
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
    // Each bank check takes 0.4 s: the third, before attach, has 0.2 s left.
    for _ in 0..4 {
        fixture.answer(
            "context",
            Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}))
                .delayed(Duration::from_millis(400)),
        );
    }
    assert!(enter_thread(&board).await.is_err());
    assert_eq!(fixture.count("/attach"), 0);
    board.close().await;
}

// F7: a re-entry (here a pruned address) spends the same network deadline
// as the attempt that led to it.
#[tokio::test]
async fn a_re_entry_shares_the_one_network_deadline() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let config = adapter_config(&fixture, &home);
    Adapter::enter(config.clone()).await.unwrap().close().await;
    let delay = Duration::from_millis(700);
    fixture.answer(
        "attach",
        Answer::json(404, json!({"error":"instance_not_found"})).delayed(delay),
    );
    fixture.answer(
        "register",
        Answer::json(200, json!({"agent_id":"fixture-agent","credential":"k2"})).delayed(delay),
    );
    // 0.7 s each, 1.4 s in all, against one 1.2 s deadline.
    let failure =
        match enter_within(config, Duration::from_millis(1200), Duration::from_secs(10)).await {
            Ok(_) => panic!("the re-entry got a deadline of its own"),
            Err(failure) => failure,
        };
    assert!(failure.network_timeout(), "{failure:?}");
    assert_eq!(fixture.count("/register"), 2);
}

// F2: close never hangs on a disk: with a digest write stuck, it returns
// within about one local bound and says once that the job finishes on its
// own.
#[tokio::test]
async fn close_with_a_stuck_digest_write_returns_within_about_the_bound() {
    let name = "close_with_a_stuck_digest_write_returns_within_about_the_bound";
    if let Some(stderr) = child_stderr(name) {
        assert_eq!(
            lines_with(&stderr, "while this session closed; it finishes on its own"),
            1,
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |options| {
        options.timing.local_step = Duration::from_secs(1);
    })
    .await;
    let adapter = enter_thread(&board).await.unwrap();
    drop(adapter);
    let digest = board.config(Some(BANK), None).digest.unwrap();
    hold_queue(&digest, Duration::from_secs(6));
    let started = tokio::time::Instant::now();
    board.close().await;
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "close waited {:?} for a stuck disk",
        started.elapsed()
    );
}

// F3: a failure recorded while a recovering re-attach waits for its writes
// is not cleared by that re-attach, and no "restored" line is printed for
// it.
#[tokio::test]
async fn a_failure_recorded_during_a_recovering_reattach_survives_it() {
    let name = "a_failure_recorded_during_a_recovering_reattach_survives_it";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("live coordination delivery unavailable; retrying"),
            "{stderr}"
        );
        assert!(
            !stderr.contains("live coordination delivery restored"),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = Adapter::enter(adapter_config(&fixture, &home))
        .await
        .unwrap();
    let digest = home.0.join("digest.txt");
    let _slow = state::slow_disk::slow(&home.0, Duration::from_millis(1500));
    let attaches = fixture.count("/attach");
    // One unreadable bank check degrades delivery; the renew loop's
    // re-attach (after a 1 s backoff) gets a reply whose digest differs, so
    // its update writes the digest on the slow disk.
    fixture.answer("context", Answer::text(200, b"<html>proxy</html>"));
    fixture.answer(
        "attach",
        Answer::json(
            200,
            json!({"generation":1,"pending_count":2,"pending_preview":[]}),
        ),
    );
    assert!(!adapter.downgrade_to_pull().await);
    tokio::time::timeout(Duration::from_secs(10), async {
        while fixture.count("/attach") == attaches || state::slow_disk::writes(&digest) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the recovering re-attach never wrote the digest");
    // Inside that write another call fails, recording a newer failure.
    fixture.answer("context", Answer::text(200, b"<html>proxy</html>"));
    assert!(!adapter.downgrade_to_pull().await);
    // The renew loop's next re-attach comes only after the pass above has
    // finished, cleared or not; holding its answer keeps that next pass
    // from clearing the newer failure before the hint is read.
    let seen = fixture.count("/attach");
    let (next, held) = Answer::json(
        200,
        json!({"generation":1,"pending_count":2,"pending_preview":[]}),
    )
    .gated();
    fixture.answer("attach", next);
    // A pass that wrongly cleared the failure makes no further attempt, so
    // this wait then ends on its timeout and the hint shows the clear.
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while fixture.count("/attach") == seen {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let hint = adapter.deliver_hint().await.unwrap_or_default();
    assert!(
        hint.contains("degraded"),
        "the failure recorded during the re-attach was cleared: {hint:?}"
    );
    assert!(
        fixture.count("/attach") > seen,
        "the renew loop never went on recovering from the newer failure"
    );
    held.release();
    adapter.close().await;
}

// F8: a watermark the entry could not read in time is not taken as 0: no
// digest is written numbered below the one on disk, in-band hints still
// come, and the next update, which reads it, numbers the digest above it.
#[tokio::test]
async fn a_watermark_not_read_in_time_numbers_no_digest_below_it() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |options| {
        options.timing.local_step = Duration::from_millis(500);
    })
    .await;
    let digest = board.config(Some(BANK), None).digest.unwrap();
    state::private_dir(digest.parent().unwrap()).unwrap();
    state::atomic_write(&digest, b"7\nan earlier digest\n", None).unwrap();
    hold_queue(&digest, Duration::from_millis(1500));
    let adapter = enter_thread(&board).await.unwrap();
    assert!(
        adapter.deliver_hint().await.is_some(),
        "no in-band hint while the watermark was unknown"
    );
    let first = || {
        std::fs::read_to_string(&digest)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned()
    };
    state::drain(&digest).await;
    assert_eq!(first(), "7", "a digest numbered below the hooks' went out");
    adapter.heartbeat().await.unwrap();
    state::drain(&digest).await;
    assert_eq!(first(), "8");
    drop(adapter);
    board.close().await;
}

// F9: the listeners' records are read on their own queue, so a slow write
// queued on the digest's (a `.ring`) does not make the heartbeat send the
// lease as 0.
#[tokio::test]
async fn a_slow_ring_write_does_not_hide_the_armed_lease_from_the_heartbeat() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    config.ring = true;
    let digest = config.digest.clone().unwrap();
    let adapter = enter_within(config, Duration::from_secs(3), Duration::from_millis(500))
        .await
        .unwrap();
    let expiry = super::liveness::now() + 30.0;
    std::fs::write(
        digest.with_extension("wait-armed"),
        format!("token\n{expiry}\n"),
    )
    .unwrap();
    hold_queue(&digest, Duration::from_secs(2));
    adapter.heartbeat().await.unwrap();
    let sent = fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|request| request.path.ends_with("/heartbeat"))
        .and_then(|request| request.body["ring_armed_until"].as_f64())
        .unwrap_or_default();
    assert!(
        (sent - expiry).abs() < 0.01,
        "sent {sent}, armed until {expiry}"
    );
    adapter.close().await;
}

// F10 (1): one queue hung for the whole entry costs it one local bound,
// not one per step on that queue, and one line.
#[tokio::test]
async fn a_hung_digest_queue_costs_one_bound_and_one_line() {
    let name = "a_hung_digest_queue_costs_one_bound_and_one_line";
    if let Some(stderr) = child_stderr(name) {
        assert_eq!(
            lines_with(&stderr, "pseudolife-mcp: writing"),
            1,
            "{stderr}"
        );
        assert!(!stderr.contains("Board registration stopped"), "{stderr}");
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |options| {
        options.timing.local_step = Duration::from_secs(1);
    })
    .await;
    let digest = board.config(Some(BANK), None).digest.unwrap();
    hold_queue(&digest, Duration::from_secs(8));
    let started = tokio::time::Instant::now();
    let adapter = enter_thread(&board)
        .await
        .unwrap_or_else(|hint| panic!("the accepted registration was dropped: {hint}"));
    assert!(
        started.elapsed() < Duration::from_millis(2800),
        "{:?}",
        started.elapsed()
    );
    drop(adapter);
    board.close().await;
}

/// A session start (`Board::attach`) with these local bounds, its digest
/// and state folders slowed as given.
async fn slow_start(
    fixture: &Fixture,
    home: &Home,
    local_step: Duration,
    total: Duration,
) -> (Arc<Board>, Duration) {
    let runtime = runtime(fixture, false);
    let mut options = options(&runtime, home, "1");
    options.timing.local_step = local_step;
    options.timing.startup_local_total = total;
    let started = tokio::time::Instant::now();
    let board = Board::attach_options(runtime, options).await;
    (board, started.elapsed())
}

// F11 (a): on a uniformly slow disk whose steps each fit their own bound
// but not the start's total, the start returns within about the total; the
// digest steps it cut are reported once and land in the background.
#[tokio::test]
async fn a_start_on_a_uniformly_slow_disk_returns_within_its_total() {
    let name = "a_start_on_a_uniformly_slow_disk_returns_within_its_total";
    if let Some(stderr) = child_stderr(name) {
        assert_eq!(
            lines_with(&stderr, "this session's start allows its file steps"),
            1,
            "{stderr}"
        );
        assert!(!stderr.contains("Board registration stopped"), "{stderr}");
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let delay = Duration::from_millis(900);
    let _state = state::slow_disk::slow(&home.0.join("agents"), delay);
    let _digests = state::slow_disk::slow(&home.0.join("digests"), delay);
    let (board, took) = slow_start(
        &fixture,
        &home,
        Duration::from_secs(5),
        Duration::from_secs(1),
    )
    .await;
    assert!(took < Duration::from_millis(1800), "{took:?}");
    assert!(matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    let digest = board.config(None, None).digest.unwrap();
    state::drain(&digest).await;
    assert!(digest.exists() && digest.with_extension("agent").exists());
    board.close().await;
}

// F11 (b): a sum of local steps just under the total registers inline, as
// before, with nothing reported.
#[tokio::test]
async fn a_start_just_under_its_total_registers_inline() {
    let name = "a_start_just_under_its_total_registers_inline";
    if let Some(stderr) = child_stderr(name) {
        assert!(!stderr.contains("Fix: check that disk"), "{stderr}");
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let delay = Duration::from_millis(250);
    let _state = state::slow_disk::slow(&home.0.join("agents"), delay);
    let _digests = state::slow_disk::slow(&home.0.join("digests"), delay);
    let (board, _) = slow_start(
        &fixture,
        &home,
        Duration::from_secs(5),
        Duration::from_millis(1500),
    )
    .await;
    assert!(matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    let digest = board.config(None, None).digest.unwrap();
    assert!(digest.exists() && digest.with_extension("agent").exists());
    board.close().await;
}

// F11 (c): a step that starts just before the total runs out is cut at the
// total, not at its own bound.
#[tokio::test]
async fn a_step_near_the_end_of_the_total_is_cut_at_the_total() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let _state = state::slow_disk::slow(&home.0.join("agents"), Duration::from_millis(800));
    let _digests = state::slow_disk::slow(&home.0.join("digests"), Duration::from_secs(3));
    let (board, took) = slow_start(
        &fixture,
        &home,
        Duration::from_secs(5),
        Duration::from_secs(1),
    )
    .await;
    assert!(took < Duration::from_millis(1800), "{took:?}");
    assert!(matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    board.close().await;
}

// F11 (d): one hung disk behind both the digest's and the T3 binding's
// queues still lets the start return within about the total.
#[tokio::test]
async fn a_start_behind_hung_digest_and_binding_queues_returns_within_its_total() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let agent = "0123456789abcdef0123456789abcdef";
    fixture.answer(
        "register",
        Answer::json(
            200,
            json!({"agent_id":agent,"credential":"fixture-agent-key"}),
        ),
    );
    let runtime = runtime(&fixture, false);
    let mut options = options(&runtime, &home, "1");
    options.timing.local_step = Duration::from_secs(3);
    options.timing.startup_local_total = Duration::from_millis(3500);
    options.home = home.0.clone();
    options.host = super::host::Detected::Route {
        thread_id: "thread".into(),
        env: "env".into(),
    };
    let digest = home.0.join("digests").join(digest_name());
    let binding =
        super::host::binding_path(&super::host::bindings_root(&home.0), BANK, agent).unwrap();
    hold_queue(&digest, Duration::from_secs(10));
    hold_queue(&binding, Duration::from_secs(10));
    let started = tokio::time::Instant::now();
    let board = Board::attach_options(runtime, options).await;
    let took = started.elapsed();
    assert!(took < Duration::from_millis(4700), "{took:?}");
    assert!(matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    board.close().await;
}

// F11 (e): a state save cut by the start's total sends registration to the
// background retry, which has no total: it registers, and its own slow
// digest steps are waited for, not cut.
#[tokio::test]
async fn a_start_cut_at_its_state_save_registers_in_the_background() {
    let name = "a_start_cut_at_its_state_save_registers_in_the_background";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("coordination registration did not complete at startup: writing "),
            "{stderr}"
        );
        assert_eq!(
            lines_with(&stderr, "this session's start allows its file steps"),
            1,
            "{stderr}"
        );
        assert!(
            stderr.contains("coordination registered after a startup delay"),
            "{stderr}"
        );
        assert!(!stderr.contains("Board registration stopped"), "{stderr}");
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let _state = state::slow_disk::slow(&home.0.join("agents"), Duration::from_millis(1500));
    let _digests = state::slow_disk::slow(&home.0.join("digests"), Duration::from_millis(700));
    let (board, took) = slow_start(
        &fixture,
        &home,
        Duration::from_secs(5),
        Duration::from_secs(1),
    )
    .await;
    assert!(took < Duration::from_millis(1800), "{took:?}");
    assert!(!matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    assert!(
        settled(&board, Duration::from_secs(15)).await,
        "never registered"
    );
    // The background attempt reads the address the cut start saved, and
    // registers no second one.
    assert_eq!(fixture.count("/register"), 1);
    let digest = board.config(None, None).digest.unwrap();
    assert!(digest.exists() && digest.with_extension("agent").exists());
    board.close().await;
}

// F4: a binding write over its bound is reported once, by one line that
// says when it is written again, not also as a failed write.
#[tokio::test]
async fn a_binding_write_over_its_bound_is_reported_once() {
    let name = "a_binding_write_over_its_bound_is_reported_once";
    if let Some(stderr) = child_stderr(name) {
        let lines = stderr
            .lines()
            .filter(|line| line.contains("route binding") || line.contains("t3-routes"))
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{stderr}");
        assert!(
            lines[0].contains("is written again on the next re-attach or offer"),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let agent = "0123456789abcdef0123456789abcdef";
    fixture.answer(
        "register",
        Answer::json(
            200,
            json!({"agent_id":agent,"credential":"fixture-agent-key"}),
        ),
    );
    let mut config = adapter_config(&fixture, &home);
    config.host = super::host::Detected::Route {
        thread_id: "thread".into(),
        env: "env".into(),
    };
    let root = super::host::bindings_root(&home.0);
    config.bindings = Some(root.clone());
    config.stand_down = true;
    let adapter = enter_within(config, Duration::from_secs(3), Duration::from_millis(500))
        .await
        .unwrap();
    let binding = super::host::binding_path(&root, BANK, agent).unwrap();
    hold_queue(&binding, Duration::from_millis(1500));
    fixture.heartbeat.lock().unwrap().push_back((
        200,
        json!({"generation":1,"pending_count":0,"pending_preview":[],"ring_offer":{"generation":1}}),
    ));
    adapter.heartbeat().await.unwrap();
    state::drain(&binding).await;
    adapter.close().await;
}

// Tests below use this fix's own helpers (`wait_local`).

// F10 (2): a job that outlasted a wait and then finished has freed its
// queue: the next step there is waited for as usual.
#[tokio::test]
async fn a_queue_whose_overrun_job_finished_waits_as_usual() {
    use super::adapter::{Bound, quietly_bounded};
    let home = Home::new();
    let queue = home.0.join("queue");
    let bound = Bound::step(Some(Duration::from_millis(300)));
    let (held, running, release) = gated_job(&queue, || ());
    running.await.unwrap();
    assert!(quietly_bounded(&bound, &queue, held).await.is_none());
    drop(release);
    state::drain(&queue).await;
    // The next job ends a moment after it starts. A wait cut at once gives
    // up within a timer tick, before that; a wait that runs has 10 s.
    let (next, running, release) = gated_job(&queue, || 42);
    let long = Bound::step(Some(Duration::from_secs(10)));
    let waited = quietly_bounded(&long, &queue, next);
    let (result, ()) = tokio::join!(waited, async {
        if running.await.is_ok() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            drop(release);
        }
    });
    assert_eq!(result, Some(Ok(42)));
}

// F10 (3): a hung queue does not shorten another queue's bound: the state
// disk is healthy while the digest disk hangs.
#[tokio::test]
async fn a_hung_digest_queue_leaves_the_state_save_its_bound() {
    use super::adapter::{Bound, quietly_bounded};
    let fixture = Fixture::new(0);
    let home = Home::new();
    let bound = Duration::from_millis(1500);
    let board = codex_board(&fixture, &home, |options| {
        options.timing.local_step = bound;
    })
    .await;
    let digest = board.config(Some(BANK), None).digest.unwrap();
    hold_queue(&digest, Duration::from_secs(6));
    // A wait on the digest's queue outlasts its bound: that queue is stuck.
    assert!(
        quietly_bounded(&Bound::step(Some(bound)), &digest, state::drain(&digest))
            .await
            .is_none()
    );
    let _state = state::slow_disk::slow(&home.0.join("agents"), Duration::from_millis(300));
    let adapter = enter_thread(&board)
        .await
        .unwrap_or_else(|hint| panic!("the healthy state disk was cut: {hint}"));
    assert!(board.config(Some(BANK), None).state.unwrap().exists());
    drop(adapter);
    board.close().await;
}

// F10 (4): the job a wait gave up on still runs to its end, and a step
// queued behind it (an `async fn`'s, queued on its first poll) is not waited
// for, still queued, and does not overtake it.
#[tokio::test]
async fn a_hung_job_runs_to_its_end_and_nothing_overtakes_it() {
    use super::adapter::{Bound, Late, quietly_bounded, wait_local};
    let home = Home::new();
    let queue = home.0.join("queue");
    let step = Duration::from_millis(300);
    let bound = Bound::step(Some(step));
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (held, running, release) = {
        let order = order.clone();
        gated_job(&queue, move || order.lock().unwrap().push("held"))
    };
    running.await.unwrap();
    assert!(quietly_bounded(&bound, &queue, held).await.is_none());
    let behind = {
        let (order, queue) = (order.clone(), queue.clone());
        async move {
            state::offload(&queue, move || {
                order.lock().unwrap().push("behind");
                Ok(())
            })
            .await
        }
    };
    // The held job cannot end while gated, so a wait for it would run its
    // whole bound; with a bound far past the timeout, only a wait that did
    // not wait returns in time.
    let long = Duration::from_secs(60);
    let behind = tokio::time::timeout(
        Duration::from_secs(10),
        wait_local(&Bound::step(Some(long)), &queue, behind),
    )
    .await
    .expect("the step behind the hung job was waited for");
    assert_eq!(behind.err(), Some(Late::Behind(long)));
    drop(release);
    state::drain(&queue).await;
    assert_eq!(*order.lock().unwrap(), ["held", "behind"]);
}
