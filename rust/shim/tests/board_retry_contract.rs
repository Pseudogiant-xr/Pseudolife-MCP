mod board_fixture;
use board_fixture::*;
use pseudolife_stdio::board::{Board, Options, Preparation, adapter::Adapter, policy};
use serde_json::json;
use std::time::Duration;

fn fast(runtime: &pseudolife_stdio::lifecycle::Runtime, home: &Home, setting: &str) -> Options {
    let mut options = options(runtime, home, setting);
    // Accelerate only the backoff. A gated 350 ms registration on 2026-10-11
    // made the old 300 ms retry budget register twice; client and private-file
    // setup must retain their production budgets even on a loaded runner.
    options.timing.retry_delays = [Duration::from_millis(40); 6];
    options
}
fn capture(name: &str, expected: &[&str], absent: &[&str]) -> bool {
    if std::env::var("PSEUDOLIFE_BOARD_TEST_CHILD").ok().as_deref() == Some(name) {
        return false;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env("PSEUDOLIFE_BOARD_TEST_CHILD", name)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    for text in expected {
        assert!(stderr.contains(text), "missing {text}: {stderr}");
    }
    for text in absent {
        assert!(!stderr.contains(text), "unexpected {text}: {stderr}");
    }
    true
}
async fn forward(board: &Board, required: bool) -> pseudolife_stdio::board::PreparedCall {
    let Preparation::Forward(call) = board
        .prepare_call(
            if required {
                "memory_agents"
            } else {
                "memory_search"
            },
            Some(json!({"action":"update"}).as_object().unwrap().clone()),
            &json!({"threadId":BANK}),
        )
        .await
        .unwrap()
    else {
        panic!("forward");
    };
    call
}
async fn registered(board: &Board) -> pseudolife_stdio::board::PreparedCall {
    // Hosted Windows on 2026-10-09 reached recovery but exceeded the old 2 s
    // observer (runs 37987593201/1 and 37992417769). Allow one production retry
    // attempt and its validation; the identity and one-shot hint stay required.
    let timing = pseudolife_stdio::board::Timing::default();
    tokio::time::timeout(timing.retry_attempt + timing.startup, async {
        loop {
            if let Ok(Preparation::Forward(call)) = board
                .prepare_call(
                    "memory_agents",
                    Some(json!({"action":"update"}).as_object().unwrap().clone()),
                    &json!({"threadId":BANK}),
                )
                .await
                && call.operation.headers.contains_key("x-pl-agent")
            {
                return call;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .unwrap()
}
async fn unregistered(board: &Board) -> pseudolife_stdio::board::PreparedCall {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(Preparation::Forward(call)) = board
                .prepare_call(
                    "memory_agents",
                    Some(json!({"action":"update"}).as_object().unwrap().clone()),
                    &json!({"threadId":BANK}),
                )
                .await
            {
                assert!(!call.operation.headers.contains_key("x-pl-agent"));
                return call;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("refused probe did not leave pending coordination")
}
fn outage(mode: &str) -> Answer {
    match mode {
        "refused" => Answer::text(0, b""),
        "overloaded" => Answer::json(503, json!({"error":"context_unavailable"})),
        _ => Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}))
            .delayed(Duration::from_millis(90)),
    }
}

async fn attach(
    runtime: std::sync::Arc<pseudolife_stdio::lifecycle::Runtime>,
    options: Options,
    gate: Option<&mut ResponseGate>,
) -> std::sync::Arc<Board> {
    let Some(gate) = gate else {
        return Board::attach_options(runtime, options).await;
    };
    // Expire only the deliberately held startup request. Keep virtual time
    // still during real client setup; the blocker bounds a missing gate too.
    let (hold, release) = std::sync::mpsc::channel::<()>();
    let clock = tokio::task::spawn_blocking(move || {
        let _ = release.recv_timeout(Duration::from_secs(15));
    });
    tokio::time::pause();
    let startup = options.timing.startup;
    let pending = tokio::spawn(Board::attach_options(runtime, options));
    gate.wait().await;
    tokio::time::advance(startup + Duration::from_millis(1)).await;
    // Keep time frozen while the expired startup timer runs. A later request
    // timeout must not substitute for the startup deadline under test.
    let finish_by = std::time::Instant::now() + Duration::from_secs(1);
    while !pending.is_finished() && std::time::Instant::now() < finish_by {
        tokio::task::yield_now().await;
    }
    let completed = pending.is_finished();
    if !completed {
        pending.abort();
    }
    tokio::time::resume();
    drop(hold);
    clock.await.unwrap();
    gate.release();
    assert!(
        completed,
        "attach did not finish at the frozen startup deadline"
    );
    pending.await.unwrap()
}

#[tokio::test]
async fn board_retry_slow_successful_attempt_registers_once() {
    let fixture = Fixture::new(0);
    fixture.answer("context", outage("overloaded"));
    // Healthy setup may exceed the gate's former 2 s observer while staying
    // inside the production request budget. It is not the held registration.
    fixture.answer(
        "context",
        Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}))
            .delayed(Duration::from_millis(2100)),
    );
    let (answer, mut gate) = Answer::json(
        200,
        json!({"agent_id":"fixture-agent","credential":"fixture-agent-key"}),
    )
    .gated();
    fixture.answer("register", answer);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    // Freeze before retry setup as well as while registration is held. Real
    // socket and private-file setup consume none of the virtual phase budget.
    let (hold, release) = std::sync::mpsc::channel::<()>();
    let clock = tokio::task::spawn_blocking(move || {
        let _ = release.recv_timeout(Duration::from_secs(15));
    });
    tokio::time::pause();
    let options = fast(&runtime, &home, "1");
    let backoff = options.timing.retry_delays[0];
    let board = Board::attach_options(runtime.clone(), options).await;
    tokio::task::yield_now().await;
    // Cross the timer wheel's millisecond tick as well as the backoff deadline.
    tokio::time::advance(backoff + Duration::from_millis(1)).await;
    gate.wait().await;
    // Pin the fixture budget: a successful 350 ms registration must still fit
    // the production retry budget when only the backoff is accelerated.
    tokio::time::advance(Duration::from_millis(350)).await;
    tokio::task::yield_now().await;
    gate.release();
    tokio::time::resume();
    drop(hold);
    clock.await.unwrap();
    let call = registered(&board).await;
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    assert_eq!(fixture.count("/register"), 1);
    board.close().await;
}

#[tokio::test]
async fn board_retry_transient_startup_matrix() {
    if capture(
        "board_retry_transient_startup_matrix",
        &[
            "registration is retried in the background",
            "coordination registered after a startup delay",
        ],
        &[],
    ) {
        return;
    }
    for mode in ["refused", "overloaded", "hung"] {
        let fixture = Fixture::new(0);
        let mut gate = if mode == "hung" {
            let (answer, gate) = outage(mode).gated();
            fixture.answer("context", answer);
            Some(gate)
        } else {
            fixture.answer("context", outage(mode));
            None
        };
        // The retry's answer is held until the pending refusal has been
        // checked: with only a 40 ms backoff, a stalled runner let the
        // registration land first (#2346).
        let (retried, mut retry) =
            Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"})).gated();
        fixture.answer("context", retried);
        let home = Home::new();
        let runtime = runtime(&fixture, false);
        let board = attach(runtime.clone(), fast(&runtime, &home, "1"), gate.as_mut()).await;
        retry.wait().await;
        let error = board
            .prepare_call(
                "memory_agents",
                Some(json!({"action":"update"}).as_object().unwrap().clone()),
                &json!({}),
            )
            .await
            .err()
            .unwrap();
        assert_eq!(error.message, policy::PENDING);
        assert_eq!(error.data.unwrap()["operation_outcome"], "not_dispatched");
        assert_eq!(fixture.count("/register"), 0);
        retry.release();
        let call = registered(&board).await;
        assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
        assert_eq!(
            call.operation.headers["x-pl-agent-key"],
            "fixture-agent-key"
        );
        board.close().await;
        assert!(
            fixture
                .requests
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .path
                .ends_with("/detach")
        );
    }
}
#[tokio::test]
async fn board_retry_fixture_serves_context_while_an_accepted_connection_is_empty() {
    use std::{io::Read, net::TcpStream};

    let mut fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), fast(&runtime, &home, "1")).await;
    registered(&board).await;
    let before = fixture.count("/context");
    let (call, mut empty) = tokio::time::timeout(Duration::from_secs(2), async {
        let empty = TcpStream::connect(fixture.url.trim_start_matches("http://")).unwrap();
        fixture.wait_connection(&empty).await;
        (forward(&board, true).await, empty)
    })
    .await
    .expect("accepted empty connection blocked context validation");
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    assert!(fixture.count("/context") > before);
    empty.set_nonblocking(true).unwrap();
    assert!(
        matches!(empty.peek(&mut [0]), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "fixture closed the held socket before context validation completed"
    );
    empty.set_nonblocking(false).unwrap();
    board.close().await;
    let accepted = fixture.accepted_connections();
    assert_eq!(
        fixture.close(),
        accepted,
        "fixture did not join every handler"
    );
    empty
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    assert_eq!(
        empty.read(&mut [0]).unwrap(),
        0,
        "fixture kept its socket open"
    );
}

#[tokio::test]
async fn board_retry_registered_note_once_after_validated_call() {
    if capture(
        "board_retry_registered_note_once_after_validated_call",
        &["coordination registered after"],
        &[],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    fixture.answer("context", outage("overloaded"));
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), fast(&runtime, &home, "1")).await;
    // The retry attaches only after the state file's durable write. On the
    // Windows dev VM on 2026-10-19 that write took up to 3.1 s beside this
    // binary's other tests, and the old 2 s observer failed 4 of 40 loops.
    // Allow one production retry attempt; `startup` is slack for a second
    // attempt, which reuses the saved state when a write outlasts the first.
    let timing = pseudolife_stdio::board::Timing::default();
    fixture
        .wait_within("/attach", 1, timing.retry_attempt + timing.startup)
        .await;
    *fixture.bank.lock().unwrap() = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb".into();
    let call = forward(&board, false).await;
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    assert!(
        !board
            .finish_call(&call, &mut result)
            .await
            .unwrap_or_default()
            .contains(policy::REGISTERED)
    );
    *fixture.bank.lock().unwrap() = BANK.into();
    let call = registered(&board).await;
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    assert!(
        board
            .finish_call(&call, &mut result)
            .await
            .unwrap()
            .starts_with(policy::REGISTERED)
    );
    for _ in 0..2 {
        let mut result = rmcp::model::CallToolResult::success(vec![]);
        assert!(board.finish_call(&call, &mut result).await.is_none());
    }
    board.close().await;
}
#[tokio::test]
async fn board_retry_permanent_startup_forwarding_is_not_retried() {
    if capture(
        "board_retry_permanent_startup_forwarding_is_not_retried",
        &["coordination unavailable; memory proxy remains active"],
        &["retried"],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    fixture.answer("context", Answer::json(401, json!({})));
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let mut timing = fast(&runtime, &home, "1");
    // The permanent startup refusal uses the production client setup budget.
    timing.timing.startup = pseudolife_stdio::board::Timing::default().startup;
    // Attach returns only after the refusal was classified. A retry would
    // have been announced on stderr before attach returned, which the parent
    // process refuses ("retried" above), so no sleep has to outwait one.
    let board = Board::attach_options(runtime.clone(), timing).await;
    let call = forward(&board, true).await;
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    assert_eq!(fixture.count("/context"), 1);
    board.close().await;
}
#[tokio::test]
async fn board_retry_permanent_later_refusal_stops_and_hints_once() {
    if capture(
        "board_retry_permanent_later_refusal_stops_and_hints_once",
        &["coordination unavailable; memory proxy remains active"],
        &[],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    fixture.answer("context", outage("refused"));
    fixture.answer("context", Answer::json(401, json!({})));
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), fast(&runtime, &home, "1")).await;
    fixture.wait("/context", 2).await;
    // The retry has stopped once a required call is no longer refused as
    // pending; the stop and its hint are set together under one lock.
    let call = unregistered(&board).await;
    assert_eq!(fixture.count("/context"), 2);
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    assert!(
        board
            .finish_call(&call, &mut result)
            .await
            .unwrap()
            .contains("stopped retrying")
    );
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    assert!(board.finish_call(&call, &mut result).await.is_none());
    board.close().await;
}
#[tokio::test]
async fn board_retry_close_cancels_hung_and_continuously_refused_attempts() {
    for mode in ["refused", "hung"] {
        let fixture = Fixture::new(0);
        let mut gate = if mode == "hung" {
            let (answer, gate) = outage(mode).gated();
            fixture.answer("context", answer);
            Some(gate)
        } else {
            fixture.answer("context", outage(mode));
            None
        };
        // A hung retry's answer is held until close has begun: a 90 ms answer
        // let a close slowed by the runner see it land and register (#2346).
        let mut held = None;
        for retry in 0..19 {
            if mode == "hung" && retry == 0 {
                let (answer, gate) = outage(mode).gated();
                fixture.answer("context", answer);
                held = Some(gate);
            } else {
                fixture.answer("context", outage(mode));
            }
        }
        let home = Home::new();
        let runtime = runtime(&fixture, false);
        let board = attach(runtime.clone(), fast(&runtime, &home, "1"), gate.as_mut()).await;
        fixture.wait("/context", 2).await;
        // Close cancels the retry before its first await, so one poll has
        // done that; only then is the held answer let through. A retry close
        // did not cancel takes it and registers, and a close that waited
        // instead would hang on it or run the refusals out; all fail below.
        let close = board.close();
        tokio::pin!(close);
        let closed = tokio::select! {
            biased;
            () = &mut close => true,
            () = std::future::ready(()) => false,
        };
        if let Some(held) = &held {
            held.release();
        }
        if !closed {
            tokio::time::timeout(Duration::from_secs(10), close)
                .await
                .expect("close waited for the retry instead of cancelling it");
        }
        let count = fixture.count("/context");
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(fixture.count("/context"), count);
        assert_eq!(fixture.count("/register"), 0);
    }
}
#[tokio::test]
async fn board_retry_cancelled_attach_waits_out_attachment_busy() {
    let fixture = Fixture::new(0);
    let (answer, mut gate) = Answer::json(200, json!({"generation":1,"pending_count":0})).gated();
    fixture.answer("attach", answer);
    fixture.answer(
        "attach",
        Answer::json(409, json!({"error":"attachment_busy"})),
    );
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = attach(runtime.clone(), fast(&runtime, &home, "1"), Some(&mut gate)).await;
    let call = registered(&board).await;
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    assert_eq!(fixture.count("/register"), 1);
    assert_eq!(fixture.count("/attach"), 3);
    board.close().await;
    assert_eq!(fixture.count("/detach"), 1);
}
async fn late_probe(codex: bool, ready: bool) {
    let fixture = Fixture::new(0);
    if ready {
        fixture.answer(
            "register",
            Answer::json(
                200,
                json!({"agent_id":"fixture-agent","credential":"fixture-agent-key"}),
            )
            .delayed(Duration::from_millis(350)),
        );
    }
    fixture.answer("coordination-start", outage("refused"));
    let (answer, mut gate) = Answer::text(
        if ready { 200 } else { 401 },
        if ready { b"ready" } else { b"" },
    )
    .gated();
    fixture.answer("coordination-start", answer);
    let home = Home::new();
    let runtime = runtime(&fixture, codex);
    let mut timing = fast(&runtime, &home, "");
    // This case forces probe recovery, not a registration timeout. The 350 ms
    // reply proves the old 300 ms accelerated retry needlessly re-registered;
    // use the production setup budgets in both host modes.
    let production = pseudolife_stdio::board::Timing::default();
    timing.timing.startup = production.startup;
    timing.timing.retry_attempt = production.retry_attempt;
    let board = Board::attach_options(runtime.clone(), timing).await;
    assert!(!board.board_checkin().await);
    gate.wait().await;
    assert_eq!(fixture.count("coordination-start"), 2);
    gate.release();
    if ready {
        let call = registered(&board).await;
        assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
        assert_eq!(fixture.count("/register"), 1);
        let mut result = rmcp::model::CallToolResult::success(vec![]);
        assert!(
            board
                .finish_call(&call, &mut result)
                .await
                .unwrap()
                .starts_with(policy::REGISTERED)
        );
    } else {
        let call = unregistered(&board).await;
        assert_eq!(fixture.count("/register"), 0);
        assert!(!call.operation.headers.contains_key("x-pl-agent"));
    }
    board.close().await;
    assert_eq!(fixture.count("coordination-start"), 2);
}
#[tokio::test]
async fn board_retry_default_probe_later_serves_and_registers() {
    if capture(
        "board_retry_default_probe_later_serves_and_registers",
        &[
            "check and registration are retried",
            "coordination registered after",
        ],
        &[],
    ) {
        return;
    }
    late_probe(false, true).await;
}
#[tokio::test]
async fn board_retry_default_probe_later_refusal_stops_quietly() {
    if capture(
        "board_retry_default_probe_later_refusal_stops_quietly",
        &["check and registration are retried"],
        &["coordination unavailable"],
    ) {
        return;
    }
    late_probe(false, false).await;
}
#[tokio::test]
async fn board_retry_codex_probe_later_serves_registry() {
    if capture(
        "board_retry_codex_probe_later_serves_registry",
        &[
            "check is retried in the background",
            "Codex threads register on their next call",
        ],
        &[],
    ) {
        return;
    }
    late_probe(true, true).await;
}
#[tokio::test]
async fn board_retry_codex_probe_later_refusal_stops_quietly() {
    if capture(
        "board_retry_codex_probe_later_refusal_stops_quietly",
        &["check is retried in the background"],
        &["coordination unavailable"],
    ) {
        return;
    }
    late_probe(true, false).await;
}
#[tokio::test]
async fn board_retry_close_while_probe_answers_registers_nothing() {
    for codex in [false, true] {
        let fixture = Fixture::new(0);
        fixture.answer("coordination-start", outage("refused"));
        let (answer, mut gate) = Answer::text(200, b"ready").gated();
        fixture.answer("coordination-start", answer);
        let home = Home::new();
        let runtime = runtime(&fixture, codex);
        let board = Board::attach_options(runtime.clone(), fast(&runtime, &home, "")).await;
        gate.wait().await;
        board.close().await;
        gate.release();
        assert_eq!(fixture.count("/register"), 0);
        assert_eq!(fixture.count("coordination-start"), 2);
    }
}
#[tokio::test]
async fn board_retry_codex_close_cancels_unanswered_probe() {
    let fixture = Fixture::new(0);
    for _ in 0..20 {
        fixture.answer("coordination-start", outage("refused"));
    }
    let home = Home::new();
    let runtime = runtime(&fixture, true);
    let board = Board::attach_options(runtime.clone(), fast(&runtime, &home, "")).await;
    fixture.wait("coordination-start", 2).await;
    board.close().await;
    let count = fixture.count("coordination-start");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(fixture.count("coordination-start"), count);
    assert_eq!(fixture.count("/register"), 0);
}
#[tokio::test]
async fn board_retry_codex_late_refusal_explains_explicit_doorbell() {
    if capture(
        "board_retry_codex_late_refusal_explains_explicit_doorbell",
        &[
            "PSEUDOLIFE_CODEX_DOORBELL needs agent coordination, which the daemon does not serve this bearer; doorbell off.",
        ],
        &[],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    fixture.answer("coordination-start", outage("refused"));
    fixture.answer("coordination-start", Answer::text(401, b""));
    let home = Home::new();
    let runtime = runtime(&fixture, true);
    let mut options = fast(&runtime, &home, "");
    options.doorbell_setting = Some("1".into());
    let board = Board::attach_options(runtime, options).await;
    fixture.wait("coordination-start", 2).await;
    // The refusal is handled once a required call is no longer refused as
    // pending: the retry sets the mode and prints the doorbell line with no
    // await between them, so the line is out before close can cancel it.
    unregistered(&board).await;
    board.close().await;
    assert_eq!(fixture.count("/register"), 0);
}

#[tokio::test]
async fn board_retry_close_wins_late_transport_failure_without_another_attempt() {
    let fixture = Fixture::new(0);
    fixture.answer("context", outage("refused"));
    // The late failure is held until close has returned, so close can only
    // return by cancelling the attempt, never by outwaiting it.
    let (late, gate) = Answer::json(503, serde_json::json!({})).gated();
    fixture.answer("context", late);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), fast(&runtime, &home, "1")).await;
    fixture.wait("context", 2).await;
    // Held, the attempt can end by itself only through its 5 s request
    // timeout, a tokio timer. On paused time that timer is the only thing
    // that can move the clock, so a close that outwaited the attempt instead
    // of cancelling it shows as five virtual seconds, whatever the runner did.
    // (close's state drain runs on spawn_blocking, which holds auto-advance
    // off; were it moved to a plain thread, this check would need revisiting.)
    tokio::time::pause();
    let closing = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(10), board.close())
        .await
        .expect("close hung on the held attempt");
    assert!(
        closing.elapsed() < Duration::from_secs(1),
        "close outwaited the held attempt instead of cancelling it"
    );
    tokio::time::resume();
    gate.release();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(fixture.count("context"), 2);
    assert_eq!(fixture.count("/register"), 0);
}

// Port of Python #838: every board call first re-checks this session's
// identity with a read-only context request. One failed check (a dropped
// connection, a cold daemon's 5xx) refused the call as "identity unavailable;
// reattach", though the identity was intact.
fn checking(runtime: &pseudolife_stdio::lifecycle::Runtime, home: &Home) -> Options {
    let mut options = fast(runtime, home, "1");
    options.timing.identity_check_retry = Duration::from_millis(10);
    options
}
fn blip(mode: &str) -> Answer {
    match mode {
        "dropped" => Answer::text(0, b""),
        // A proxy's error page, or a body reshaped on the way: complete,
        // answered 200, and not a bank identity.
        "garbled" => Answer::text(200, b"<html>proxy</html>"),
        _ => Answer::json(500, json!({"error":"coordination_unavailable"})),
    }
}
async fn board_call(board: &Board, name: &str) -> Result<Preparation, rmcp::ErrorData> {
    board
        .prepare_call(
            name,
            Some(
                json!({"action":"update","query":"x"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            &json!({}),
        )
        .await
}

#[tokio::test]
async fn board_identity_check_rides_out_one_failure() {
    for mode in ["dropped", "cold", "garbled"] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let runtime = runtime(&fixture, false);
        let board = Board::attach_options(runtime.clone(), checking(&runtime, &home)).await;
        registered(&board).await;
        let before = fixture.count("/context");
        fixture.answer("context", blip(mode));
        let Ok(Preparation::Forward(call)) = board_call(&board, "memory_agents").await else {
            panic!("{mode}: one failed identity check refused the board call");
        };
        assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
        assert_eq!(fixture.count("/context") - before, 2, "{mode}");
        board.close().await;
    }
}

#[tokio::test]
async fn board_identity_check_that_keeps_failing_names_its_cause() {
    for (mode, cause) in [
        ("dropped", "got no answer"),
        ("cold", "HTTP 500"),
        ("garbled", "answer could not be read"),
    ] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let runtime = runtime(&fixture, false);
        let board = Board::attach_options(runtime.clone(), checking(&runtime, &home)).await;
        registered(&board).await;
        let before = fixture.count("/context");
        fixture.answer("context", blip(mode));
        fixture.answer("context", blip(mode));
        let error = board_call(&board, "memory_agents").await.err().unwrap();
        assert_eq!(fixture.count("/context") - before, 2, "{mode}");
        assert_eq!(
            error.message,
            policy::identity_check_failed(
                match mode {
                    "garbled" => "context_unreadable",
                    "cold" => "context_unavailable",
                    _ => "transport_unavailable",
                },
                if mode == "cold" { Some(500) } else { None }
            )
        );
        assert!(error.message.contains(cause), "{}", error.message);
        assert!(error.message.contains("did not run") && error.message.contains("retry"));
        assert!(!error.message.contains("reattach"));
        assert_eq!(
            error.data.unwrap(),
            json!({"classification":"coordination_unavailable","phase":"initialize","operation_outcome":"not_dispatched"})
        );
        board.close().await;
    }
}

#[tokio::test]
async fn board_identity_permanent_verdict_is_refused_without_retrying() {
    // The near miss: another bank answering is a verdict about the saved
    // address, not a blip; retrying cannot change it.
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), checking(&runtime, &home)).await;
    registered(&board).await;
    let before = fixture.count("/context");
    *fixture.bank.lock().unwrap() = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb".into();
    let error = board_call(&board, "memory_agents").await.err().unwrap();
    assert_eq!(fixture.count("/context") - before, 1);
    assert_eq!(
        error.message,
        "Coordination identity is unavailable; reattach coordination and retry."
    );
    assert_eq!(
        error.data.unwrap()["classification"],
        "coordination_unavailable"
    );
    board.close().await;
}

#[tokio::test]
async fn board_identity_ordinary_call_does_not_wait_for_the_check() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), checking(&runtime, &home)).await;
    registered(&board).await;
    let before = fixture.count("/context");
    fixture.answer("context", blip("dropped"));
    fixture.answer("context", blip("dropped"));
    let Ok(Preparation::Forward(call)) = board_call(&board, "memory_search").await else {
        panic!("an ordinary memory call was refused");
    };
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    assert_eq!(fixture.count("/context") - before, 1);
    board.close().await;
}

#[tokio::test]
async fn board_identity_pending_registration_is_not_retried_as_a_blip() {
    // The near miss for a session that legitimately has no identity yet: a
    // pending registration refuses a board write at once with its own text.
    let fixture = Fixture::new(0);
    // Enough refusals that registration cannot land before the call, even
    // on a stalled runner (40 ms backoff each).
    for _ in 0..200 {
        fixture.answer("context", outage("refused"));
    }
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let mut options = fast(&runtime, &home, "1");
    // A retry would wait the whole delay: far above the bound, which leaves a
    // stalled hosted runner wide headroom.
    options.timing.identity_check_retry = Duration::from_secs(60);
    let board = Board::attach_options(runtime.clone(), options).await;
    let started = std::time::Instant::now();
    let error = board_call(&board, "memory_agents").await.err().unwrap();
    assert_eq!(error.message, policy::PENDING);
    assert!(started.elapsed() < Duration::from_secs(30));
    board.close().await;
}

#[tokio::test]
async fn board_identity_recovered_check_leaves_no_degraded_note() {
    // A check that failed once and then passed was a blip, not a delivery
    // outage: like Python's validate_snapshot, it records no failure, so
    // the call that recovered carries no "degraded" note and starts no
    // reattach. The check asks the daemon for a read-only answer.
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), checking(&runtime, &home)).await;
    let call = registered(&board).await;
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    board.finish_call(&call, &mut result).await;
    let attaches = fixture.count("/attach");
    let start = fixture.requests.lock().unwrap().len();
    fixture.answer("context", blip("dropped"));
    let Ok(Preparation::Forward(call)) = board_call(&board, "memory_agents").await else {
        panic!("one failed identity check refused the board call");
    };
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    let hint = board.finish_call(&call, &mut result).await;
    assert!(
        !hint.unwrap_or_default().contains("degraded"),
        "a recovered check left a degraded note"
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        fixture.count("/attach"),
        attaches,
        "a recovered check reattached"
    );
    let checks = fixture.requests.lock().unwrap()[start..]
        .iter()
        .filter(|request| request.path.ends_with("/context"))
        .map(|request| request.body.clone())
        .collect::<Vec<_>>();
    // The renew loop's heartbeat checks through the same path, so count
    // at least the board call's two checks, and require each to be read-only.
    assert!(checks.len() >= 2, "{checks:?}");
    assert!(
        checks.iter().all(|body| *body == json!({"read_only":true})),
        "{checks:?}"
    );
    board.close().await;
}

#[tokio::test]
async fn board_identity_refused_check_does_not_stop_background_delivery() {
    // A per-call check that the daemon (or a proxy in front of it) keeps
    // answering with something that is not a bank identity refuses that
    // call with its cause, but, as in Python's validate_snapshot, records
    // nothing: background delivery is not reported stopped or degraded, and
    // later calls carry no note. The refusal is byte for byte the Python
    // shim's (tests/test_shim_board_retry.py).
    if capture(
        "board_identity_refused_check_does_not_stop_background_delivery",
        &[],
        &["background delivery stopped", "delivery unavailable"],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), checking(&runtime, &home)).await;
    let call = registered(&board).await;
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    board.finish_call(&call, &mut result).await;
    let before = fixture.count("/context");
    fixture.answer("context", blip("garbled"));
    fixture.answer("context", blip("garbled"));
    let error = board_call(&board, "memory_agents").await.err().unwrap();
    assert_eq!(fixture.count("/context") - before, 2);
    assert_eq!(
        error.message,
        "This session's board identity could not be checked with the memory daemon (the check's answer could not be read), so this board call did not run. A failed check does not by itself mean the identity is lost: retry this call in a few seconds. If it keeps failing, check the daemon with `pseudolife-mcp doctor`."
    );
    let Ok(Preparation::Forward(call)) = board_call(&board, "memory_search").await else {
        panic!("an ordinary memory call was refused");
    };
    let mut result = rmcp::model::CallToolResult::success(vec![]);
    let hint = board
        .finish_call(&call, &mut result)
        .await
        .unwrap_or_default();
    assert!(!hint.contains("stopped"), "{hint}");
    board.close().await;
}

// 2026-10-23: one unreadable answer to a background request's identity
// check was a permanent identity verdict, so background delivery stopped
// until the credential rotated. It is an outage now: reported, retried and
// restored. The heartbeat's 20 s period is fixed, so the background request
// here is the pull downgrade's reattach, which records what it meets the
// same way (record_failure) and leaves recovery to the same renew loop.
async fn background_check(name: &str, answer: Option<Answer>) {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = Adapter::enter(adapter_config(&fixture, &home))
        .await
        .unwrap();
    let attaches = fixture.count("/attach");
    match answer {
        Some(answer) => fixture.answer("context", answer),
        None => *fixture.bank.lock().unwrap() = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb".into(),
    }
    assert!(!adapter.downgrade_to_pull().await, "{name}");
    let hint = adapter.deliver_hint().await.unwrap_or_default();
    if name == "garbled" {
        assert!(hint.contains("degraded"), "{name}: {hint}");
        // The renew loop's first reattach comes after a 1 s backoff.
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
    } else {
        assert!(hint.contains("stopped"), "{name}: {hint}");
    }
    adapter.close().await;
}

#[tokio::test]
async fn board_unreadable_context_answer_does_not_stop_background_delivery() {
    if capture(
        "board_unreadable_context_answer_does_not_stop_background_delivery",
        &[
            "live coordination delivery unavailable; retrying",
            "live coordination delivery restored",
        ],
        &["background delivery stopped"],
    ) {
        return;
    }
    background_check("garbled", Some(blip("garbled"))).await;
}

#[tokio::test]
async fn board_other_bank_context_answer_stops_background_delivery() {
    // The near miss: a readable answer naming another bank is a verdict
    // about the saved address, and still stops background delivery.
    if capture(
        "board_other_bank_context_answer_stops_background_delivery",
        &["live coordination background delivery stopped"],
        &["delivery restored"],
    ) {
        return;
    }
    background_check("other bank", None).await;
}

fn saved_address(
    fixture: &Fixture,
    path: &std::path::Path,
    bank: &str,
    principal: &str,
) -> Vec<u8> {
    let bytes = json!({"bank_url":fixture.url,"agent_id":"old-agent","credential":"fictional-old-key","version":2,"bank_id":bank,"principal":principal})
        .to_string()
        .into_bytes();
    pseudolife_stdio::board::state::atomic_write(path, &bytes, None).unwrap();
    bytes
}
fn stale(path: &std::path::Path) -> std::path::PathBuf {
    path.with_file_name(format!(
        "{}.stale",
        path.file_name().unwrap().to_string_lossy()
    ))
}
fn saved(path: &std::path::Path) -> Vec<u8> {
    pseudolife_stdio::board::state::read(path, 16384).unwrap()
}
// 2026-10-30: a client's login moved to a per-machine token (another
// principal, same bank). The saved address, bound to the old principal, was
// refused as bank_identity_mismatch on every start, so the session never
// reached the board. It now gets a fresh address, as a new session would;
// the old state is kept beside it and its key is never sent.
#[tokio::test]
async fn board_retry_principal_change_on_the_same_bank_registers_fresh() {
    if capture(
        "board_retry_principal_change_on_the_same_bank_registers_fresh",
        &[
            "pseudolife-mcp: the daemon now maps this login to a different principal than the saved coordination address was registered under (same bank); registering a new address (old state kept with a .stale suffix; mail sent to the old address is not carried over).",
        ],
        &["no longer valid on this bank"],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let config = adapter_config(&fixture, &home);
    let path = config.state.clone().unwrap();
    let original = saved_address(&fixture, &path, BANK, "previous-login");
    // An older retired record is replaced by this one (documented).
    pseudolife_stdio::board::state::atomic_write(&stale(&path), b"older retired record", None)
        .unwrap();
    let provider = config.provider.clone();
    let adapter = Adapter::enter(config).await.unwrap();
    let snapshot = provider.snapshot().unwrap();
    assert_eq!(
        adapter.validated_headers(&snapshot).await.unwrap()["x-pl-agent"],
        "fixture-agent"
    );
    adapter.close().await;
    assert_eq!(fixture.count("/register"), 1);
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.headers.contains("x-pl-agent: old-agent"))
    );
    let state: serde_json::Value = serde_json::from_slice(&saved(&path)).unwrap();
    assert_eq!(state["agent_id"], "fixture-agent");
    assert_eq!(state["principal"], "fixture");
    assert_eq!(state["bank_id"], BANK);
    assert_eq!(saved(&stale(&path)), original);
}
// The near miss: nothing changed, so the saved address is resumed as it is.
#[tokio::test]
async fn board_retry_same_bank_and_principal_resume_the_saved_address() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let config = adapter_config(&fixture, &home);
    let path = config.state.clone().unwrap();
    let original = saved_address(&fixture, &path, BANK, "fixture");
    let provider = config.provider.clone();
    let adapter = Adapter::enter(config).await.unwrap();
    let snapshot = provider.snapshot().unwrap();
    assert_eq!(
        adapter.validated_headers(&snapshot).await.unwrap()["x-pl-agent"],
        "old-agent"
    );
    adapter.close().await;
    assert_eq!(fixture.count("/register"), 0);
    assert_eq!(saved(&path), original);
    assert!(!stale(&path).exists());
}
// The near miss: the endpoint now serves a different bank, which a fresh
// address would not fix. The state is kept, nothing registers, and the
// startup line names that cause and its fix.
#[tokio::test]
async fn board_retry_saved_address_from_another_bank_is_kept_and_the_cause_named() {
    if capture(
        "board_retry_saved_address_from_another_bank_is_kept_and_the_cause_named",
        &[
            "coordination unavailable; memory proxy remains active. The saved board address (",
            "is bound to a different bank than this daemon serves",
        ],
        &[".stale", "Check the daemon's coordination setting"],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let path = home.0.join("agent.json");
    let original = saved_address(
        &fixture,
        &path,
        "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        "fixture",
    );
    let runtime = runtime(&fixture, false);
    let mut options = fast(&runtime, &home, "1");
    options.state = Some(path.clone());
    let board = Board::attach_options(runtime.clone(), options).await;
    let call = forward(&board, true).await;
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    board.close().await;
    assert_eq!(fixture.count("/register"), 0);
    assert_eq!(saved(&path), original);
    assert!(!stale(&path).exists());
}
// The near miss for the principal change: a record bound to another bank is
// refused and kept whatever its principal.
#[tokio::test]
async fn board_retry_bank_and_principal_both_changed_still_refuses() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let config = adapter_config(&fixture, &home);
    let path = config.state.clone().unwrap();
    let original = saved_address(
        &fixture,
        &path,
        "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        "previous-login",
    );
    let failure = Adapter::enter(config).await.err().unwrap();
    assert_eq!(failure.code, "bank_identity_mismatch");
    assert_eq!(failure.binding, Some("bank"));
    assert_eq!(fixture.count("/register"), 0);
    assert_eq!(saved(&path), original);
    assert!(!stale(&path).exists());
}
// Round-2 review of #1066: a legacy record naming this bank under another
// principal was refused on every start, and the hint's "restart" re-read it.
// It is now left as it is (never retired or rewritten) and a new address
// registers on the bound path, so later starts resume that one.
#[tokio::test]
async fn board_retry_legacy_record_naming_another_principal_is_left_and_replaced() {
    if capture(
        "board_retry_legacy_record_naming_another_principal_is_left_and_replaced",
        &[
            "than the saved legacy coordination address was registered under (same bank); registering a new address (the legacy record is left as it is",
        ],
        &[],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    let legacy = home.0.join("legacy.json");
    let original = saved_address(&fixture, &legacy, BANK, "previous-login");
    config.legacy_state = Some(legacy.clone());
    let path = config.state.clone().unwrap();
    let adapter = Adapter::enter(config).await.unwrap();
    adapter.close().await;
    assert_eq!(fixture.count("/register"), 1);
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.headers.contains("x-pl-agent: old-agent"))
    );
    let state: serde_json::Value = serde_json::from_slice(&saved(&path)).unwrap();
    assert_eq!(state["principal"], "fixture");
    assert_eq!(saved(&legacy), original);
    assert!(!stale(&legacy).exists());
}
// The near miss: a legacy record bound to another bank is refused, kept as it
// is, and named as the file the refusal is about.
#[tokio::test]
async fn board_retry_legacy_record_naming_another_bank_is_refused_and_named() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    let legacy = home.0.join("legacy.json");
    let original = saved_address(
        &fixture,
        &legacy,
        "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        "fixture",
    );
    config.legacy_state = Some(legacy.clone());
    let failure = Adapter::enter(config).await.err().unwrap();
    assert_eq!(failure.code, "bank_identity_mismatch");
    assert_eq!(failure.binding, Some("bank"));
    assert_eq!(failure.state_file.as_deref(), Some(legacy.as_path()));
    assert_eq!(fixture.count("/register"), 0);
    assert_eq!(saved(&legacy), original);
}
// Round-2 Codex review of #1066: after a principal-change retire, a
// registration the daemon could not take left only the .stale; the next
// attempt imported the legacy record bound under the previous principal and
// was refused for good. The retired .stale keeps the legacy record out.
#[tokio::test]
async fn board_retry_failed_registration_after_a_retire_does_not_import_the_legacy_record() {
    let fixture = Fixture::new(1);
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    let path = config.state.clone().unwrap();
    saved_address(&fixture, &path, BANK, "previous-login");
    let legacy = home.0.join("legacy.json");
    let unversioned =
        json!({"bank_url":fixture.url,"agent_id":"old-agent","credential":"fictional-old-key"})
            .to_string()
            .into_bytes();
    pseudolife_stdio::board::state::atomic_write(&legacy, &unversioned, None).unwrap();
    config.legacy_state = Some(legacy.clone());
    let failure = Adapter::enter(config.clone()).await.err().unwrap();
    assert_eq!(failure.status, Some(503));
    assert!(!path.exists() && stale(&path).exists());
    let adapter = Adapter::enter(config).await.unwrap();
    adapter.close().await;
    assert_eq!(fixture.count("/register"), 2);
    let state: serde_json::Value = serde_json::from_slice(&saved(&path)).unwrap();
    assert_eq!(state["agent_id"], "fixture-agent");
    assert_eq!(saved(&legacy), unversioned);
}
// Round-2 review of #1066: a legacy record whose address the bank pruned is
// replaced by a fresh registration, as Python's start does, instead of being
// read again after the retire.
#[tokio::test]
async fn board_retry_pruned_legacy_address_registers_fresh() {
    let fixture = Fixture::new(0);
    fixture.answer(
        "attach",
        Answer::json(404, json!({"error":"instance_not_found"})),
    );
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    let legacy = home.0.join("legacy.json");
    let original = saved_address(&fixture, &legacy, BANK, "fixture");
    config.legacy_state = Some(legacy.clone());
    let provider = config.provider.clone();
    let adapter = tokio::time::timeout(std::time::Duration::from_secs(10), Adapter::enter(config))
        .await
        .unwrap()
        .unwrap();
    let snapshot = provider.snapshot().unwrap();
    assert_eq!(
        adapter.validated_headers(&snapshot).await.unwrap()["x-pl-agent"],
        "fixture-agent"
    );
    adapter.close().await;
    assert_eq!(fixture.count("/register"), 1);
    assert_eq!(saved(&legacy), original);
}
// Round-2 review of #1066: the retire budget ends as in Python. With no
// retire left, a record that still needs one is refused as
// reservation_changed, and nothing is moved or registered.
#[tokio::test]
async fn board_retry_exhausted_retire_budget_refuses_the_record() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let config = adapter_config(&fixture, &home);
    let path = config.state.clone().unwrap();
    let original = saved_address(&fixture, &path, BANK, "previous-login");
    let failure = Adapter::enter_with(config, 0).await.err().unwrap();
    assert_eq!(failure.code, "reservation_changed");
    assert_eq!(fixture.count("/register"), 0);
    assert_eq!(saved(&path), original);
    assert!(!stale(&path).exists());
}
// Round-2 review of #1066: the Codex registry's startup line names the saved
// file the refusal is about, with the cause and the fix.
#[tokio::test]
async fn board_retry_codex_startup_line_names_a_saved_mailbox_from_another_bank() {
    // The thread's bound file name is fixed by its id; its directory is the
    // child's own temporary home.
    let named = format!(
        "{}.json) is bound to a different bank than this daemon serves",
        pseudolife_stdio::board::identity::hex_hash(BANK)
    );
    if capture(
        "board_retry_codex_startup_line_names_a_saved_mailbox_from_another_bank",
        &[
            "coordination unavailable; memory proxy remains active. The saved board address (",
            &named,
        ],
        &["Check the daemon's coordination setting"],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, true);
    let path = pseudolife_stdio::board::identity::bound_state_path(
        &home.0.join("agents"),
        &fixture.url,
        BANK,
    );
    pseudolife_stdio::board::state::private_dir(path.parent().unwrap()).unwrap();
    let original = saved_address(
        &fixture,
        &path,
        "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        "fixture",
    );
    let board = Board::attach_options(runtime.clone(), options(&runtime, &home, "1")).await;
    let _ = board
        .prepare_call(
            "memory_message",
            Some(json!({"action":"receive"}).as_object().unwrap().clone()),
            &json!({"threadId":BANK}),
        )
        .await;
    board.close().await;
    assert_eq!(fixture.count("/register"), 0);
    assert_eq!(saved(&path), original);
}
// Codex review of 22f969dc: after a deliberate retire the session registers
// fresh instead of importing the legacy record beside it, which was bound
// under the previous principal too and is never proved now.
#[tokio::test]
async fn board_retry_retired_record_does_not_fall_back_to_the_legacy_record() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    let path = config.state.clone().unwrap();
    let original = saved_address(&fixture, &path, BANK, "previous-login");
    let legacy = home.0.join("legacy.json");
    let unversioned =
        json!({"bank_url":fixture.url,"agent_id":"old-agent","credential":"fictional-old-key"})
            .to_string()
            .into_bytes();
    pseudolife_stdio::board::state::atomic_write(&legacy, &unversioned, None).unwrap();
    config.legacy_state = Some(legacy.clone());
    let adapter = Adapter::enter(config).await.unwrap();
    adapter.close().await;
    assert_eq!(fixture.count("/register"), 1);
    assert_eq!(saved(&stale(&path)), original);
    assert_eq!(saved(&legacy), unversioned);
}
// #1324: a start that meets another start of the same session holding a
// fresh, unsaved reservation of its state file retries in the background
// and registers once that reservation is gone, instead of stopping for good
// and forwarding board calls without an address.
#[tokio::test]
async fn board_retry_startup_waits_out_a_reservation_held_by_another_start() {
    if capture(
        "board_retry_startup_waits_out_a_reservation_held_by_another_start",
        &[
            "another start of this session is registering with the same private state",
            "(registration_in_progress)",
            "coordination registered after a startup delay",
        ],
        &["coordination unavailable"],
    ) {
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = runtime(&fixture, false);
    let state = pseudolife_stdio::board::identity::bound_state_path(
        &home.0.join("agents"),
        &fixture.url,
        BANK,
    );
    pseudolife_stdio::board::state::private_dir(state.parent().unwrap()).unwrap();
    // The other start's reservation: an empty state file younger than 60 s.
    drop(pseudolife_stdio::board::state::create(&state).unwrap());
    let board = Board::attach_options(runtime.clone(), fast(&runtime, &home, "1")).await;
    let error = board
        .prepare_call(
            "memory_agents",
            Some(json!({"action":"update"}).as_object().unwrap().clone()),
            &json!({}),
        )
        .await
        .err()
        .expect("a board call was forwarded without an address");
    assert_eq!(error.message, policy::PENDING);
    assert_eq!(fixture.count("/register"), 0);
    // The other start gave its reservation up.
    // The background retry opens the file every 40 ms without delete
    // sharing, so on Windows a removal can meet a sharing violation.
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while let Err(error) = std::fs::remove_file(&state) {
        assert!(std::time::Instant::now() < until, "{error}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let call = registered(&board).await;
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    assert_eq!(fixture.count("/register"), 1);
    board.close().await;
}
