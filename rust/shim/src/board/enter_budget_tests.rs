//! Registration on a slow disk (#2362): only network steps spend the
//! startup budget; each awaited local step has its own bound.
//!
//! In-crate, because the slow disk is the `#[cfg(test)]` hook in
//! `state::slow_disk`, which integration tests cannot reach.
//!
//! No verdict here rests on a healthy file step beating a short bound: a
//! slow or hung disk is a job held until the test releases it (`gated_job`,
//! `state::slow_disk::gate`), healthy steps keep bounds far above anything
//! a loaded runner takes ([`LONG`]), and "it did not wait" is a return
//! within [`SOON`], far below the bound it would otherwise have waited.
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
/// A local bound no step of these tests may reach.
const LONG: Duration = Duration::from_secs(60);
/// What a step that does not wait must return within: far below [`LONG`].
const SOON: Duration = Duration::from_secs(20);
/// A start's total for local steps in tests that hang a disk: far above
/// what a loaded runner's healthy steps take before the hung one.
const TOTAL: Duration = Duration::from_secs(10);

/// Drive the deadlines at fixture gates, so socket and disk scheduling cannot
/// consume the part of the budget the test assigns to a different phase.
struct ManualClock {
    _release: std::sync::mpsc::Sender<()>,
    expired: Arc<std::sync::atomic::AtomicBool>,
}

impl ManualClock {
    fn pause() -> Self {
        let (release, hold) = std::sync::mpsc::channel();
        let expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watchdog = expired.clone();
        // A blocking task prevents Tokio from auto-advancing while a real
        // socket or disk job is outstanding. Give it a wall-clock bound.
        tokio::task::spawn_blocking(move || {
            if hold.recv_timeout(SOON) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                watchdog.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        tokio::time::pause();
        Self {
            _release: release,
            expired,
        }
    }
}

impl Drop for ManualClock {
    fn drop(&mut self) {
        tokio::time::resume();
        if !std::thread::panicking() {
            assert!(
                !self.expired.load(std::sync::atomic::Ordering::Acquire),
                "fixture did not reach the next clock advance"
            );
        }
    }
}

async fn assert_pending_list(board: &Board, call: &super::PreparedCall) {
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    let hint = board
        .finish_call(call, &mut rmcp::model::CallToolResult::success(vec![]))
        .await
        .unwrap();
    assert!(hint.contains("still being checked"), "{hint}");
}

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

/// A child-process test's child, killed when the parent test ends before
/// the child exits. The child waits for a `release` file in the parent's
/// folder, which the parent removes as it unwinds, so a parent assert that
/// fails first would otherwise leave the child waiting for good.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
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
    match board
        .thread_adapter(BANK, None, &snapshot, true, None)
        .await?
    {
        super::ThreadAccess::Adapter(adapter) => Ok(adapter),
        super::ThreadAccess::Recovered(_) => panic!("a board operation must install an adapter"),
    }
}

#[tokio::test]
async fn a_short_board_call_preserves_the_reduced_list_warning() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    fixture.answer(
        "attach",
        Answer::json(400, json!({"error":"attachment_busy"})),
    );
    let resumed = codex_board(&fixture, &home, |_| {}).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let Ok(super::Preparation::Forward(call)) = resumed
        .prepare_call_before(
            "memory_agents",
            None,
            &json!({"threadId":BANK}),
            Some(deadline),
        )
        .await
    else {
        panic!("the short list should forward without the board identity");
    };
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    let hint = resumed
        .finish_call(&call, &mut rmcp::model::CallToolResult::success(vec![]))
        .await
        .unwrap();
    assert!(hint.contains("attachment_busy"));
    assert_eq!(fixture.count("/attach"), 2);
    resumed.close().await;
    previous.close().await;
}

#[tokio::test]
async fn a_short_busy_window_allows_only_one_final_attempt() {
    for held in [true, false] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let previous = codex_board(&fixture, &home, |_| {}).await;
        enter_thread(&previous).await.unwrap();
        let resumed = codex_board(&fixture, &home, |_| {}).await;
        let busy = || Answer::json(400, json!({"error":"attachment_busy"}));
        let (answer, mut gate) = busy().gated();
        fixture.answer("attach", answer);
        if held {
            fixture.answer("attach", busy());
        }
        let meta = json!({"threadId":BANK});
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1800);
        let list = resumed.prepare_call_before("memory_agents", None, &meta, Some(deadline));
        tokio::pin!(list);
        tokio::select! {
            _ = gate.wait() => {}
            _ = &mut list => panic!("missing initial attach"),
        }
        if !held {
            previous.close().await;
        }
        gate.release();
        let Ok(Ok(super::Preparation::Forward(call))) =
            tokio::time::timeout_at(deadline, list).await
        else {
            panic!("the roster must forward within budget");
        };
        assert_eq!(fixture.count("/attach"), 3);
        assert_eq!(call.operation.headers.contains_key("x-pl-agent"), !held);
        let update = resumed
            .prepare_call(
                "memory_agents",
                json!({"action":"update"}).as_object().cloned(),
                &meta,
            )
            .await;
        if held {
            assert_eq!(
                update.err().unwrap().data.unwrap()["operation_outcome"],
                "not_dispatched"
            );
        } else {
            let super::Preparation::Forward(update) = update.unwrap() else {
                panic!("missing update")
            };
            assert_eq!(update.operation.headers["x-pl-agent"], "fixture-agent");
        }
        assert_eq!(fixture.count("/attach"), 3);
        resumed.close().await;
        previous.close().await;
    }
}

#[tokio::test]
async fn cancelling_busy_backoff_keeps_the_confirmed_refusal() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    let resumed = codex_board(&fixture, &home, |_| {}).await;
    // The board refusal must replace the ordinary call's retry eligibility.
    let recovery = cancel_ordinary_attach_with_late_busy(&fixture, &resumed).await;
    let (answer, mut gate) = Answer::json(400, json!({"error":"attachment_busy"})).gated();
    fixture.answer("attach", answer);
    let meta = json!({"threadId":BANK});
    {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1800);
        let list = resumed.prepare_call_before("memory_agents", None, &meta, Some(deadline));
        tokio::pin!(list);
        tokio::select! {
            _ = gate.wait() => {}
            _ = &mut list => panic!("missing initial attach"),
        }
        gate.release();
        // Settlement holds the attempt lock through the reply. Drop the
        // list as soon as it releases that lock to start the backoff.
        tokio::select! {
            pending = recovery.awaiting_reply() => assert!(!pending),
            _ = &mut list => panic!("list completed before cancellation"),
        }
    }
    assert_eq!(fixture.count("/attach"), 3);
    let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
    let update = resumed
        .prepare_call(
            "memory_agents",
            json!({"action":"update"}).as_object().cloned(),
            &meta,
        )
        .await;
    assert_eq!(
        fixture.count("/attach"),
        3,
        "the cancelled wait lost its busy refusal"
    );
    assert_eq!(
        update.err().unwrap().data.unwrap()["operation_outcome"],
        "not_dispatched"
    );
    previous.close().await;
    entry.lock().await.retry.as_mut().unwrap().failed_at -= resumed.options.timing.registry_retry;
    enter_thread(&resumed).await.unwrap();
    assert_eq!(fixture.count("/attach"), 4);
    resumed.close().await;
}

#[tokio::test]
async fn a_changed_binding_supersedes_busy_before_another_attach() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    let resumed = codex_board(&fixture, &home, |_| {}).await;
    let (answer, mut gate) = Answer::json(400, json!({"error":"attachment_busy"})).gated();
    fixture.answer("attach", answer);
    let call = enter_thread(&resumed);
    tokio::pin!(call);
    tokio::select! {
        _ = gate.wait() => {}
        _ = &mut call => panic!("missing initial attach"),
    }
    fixture.answer(
        "context",
        Answer::json(200, json!({"bank_id":BANK,"principal":"changed"})),
    );
    gate.release();
    let hint = call.await.err().unwrap();
    assert!(hint.contains("different principal"), "{hint}");
    assert_eq!(enter_thread(&resumed).await.err().unwrap(), hint);
    assert_eq!(fixture.count("/attach"), 2);
    resumed.close().await;
    previous.close().await;
}

#[tokio::test]
async fn busy_retry_leaves_time_for_validation_after_backoff() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    previous.close().await;
    let resumed = codex_board(&fixture, &home, |_| {}).await;
    let (answer, mut gate) = Answer::json(400, json!({"error":"attachment_busy"})).gated();
    fixture.answer("attach", answer);
    let meta = json!({"threadId":BANK});
    let deadline = tokio::time::Instant::now() + Duration::from_millis(2100);
    let list = resumed.prepare_call_before("memory_agents", None, &meta, Some(deadline));
    tokio::pin!(list);
    tokio::select! {
        _ = gate.wait() => {}
        _ = &mut list => panic!("missing initial attach"),
    }
    fixture.answer(
        "context",
        Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}))
            .delayed(Duration::from_millis(120)),
    );
    gate.release();
    let super::Preparation::Forward(call) = list.await.unwrap() else {
        panic!("missing list")
    };
    assert_eq!(
        fixture.count("/attach"),
        3,
        "validation exhausted the remaining window"
    );
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    resumed.close().await;
}

#[tokio::test]
async fn a_pending_retry_preserves_the_next_calls_budget_and_identity() {
    for cancel_call in [true, false] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let previous = codex_board(&fixture, &home, |_| {}).await;
        enter_thread(&previous).await.unwrap();
        previous.close().await;
        fixture.answer(
            "attach",
            Answer::json(400, json!({"error":"attachment_busy"})),
        );
        let (accepted, mut reply) = Answer::json(200, json!({"generation":3})).gated();
        fixture.answer("attach", accepted);
        let resumed = codex_board(&fixture, &home, |_| {}).await;
        let update = {
            let resumed = resumed.clone();
            tokio::spawn(async move {
                resumed
                    .prepare_call_before(
                        "memory_agents",
                        json!({"action":"update"}).as_object().cloned(),
                        &json!({"threadId":BANK}),
                        Some(tokio::time::Instant::now() + Duration::from_secs(5)),
                    )
                    .await
            })
        };
        reply.wait().await;
        if cancel_call {
            update.abort();
            assert!(matches!(update.await, Err(error) if error.is_cancelled()));
        } else {
            let data = update
                .await
                .unwrap()
                .err()
                .expect("update forwarded before the grant arrived")
                .data
                .unwrap();
            assert_eq!(data["operation_outcome"], "not_dispatched");
            assert!(
                data["hint"]
                    .as_str()
                    .unwrap()
                    .contains("still being checked")
            );
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let meta = json!({"threadId":BANK});
        let Ok(Ok(super::Preparation::Forward(list))) = tokio::time::timeout_at(
            deadline,
            resumed.prepare_call_before("memory_agents", None, &meta, Some(deadline)),
        )
        .await
        else {
            panic!("the next list must leave time to forward the reduced roster")
        };
        assert!(!list.operation.headers.contains_key("x-pl-agent"));
        let hint = resumed
            .finish_call(&list, &mut rmcp::model::CallToolResult::success(vec![]))
            .await
            .unwrap();
        assert!(hint.contains("still being checked"));

        let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
        assert!(entry.lock().await.recovery.take_busy().is_none());
        reply.release();
        let Ok(super::Preparation::Forward(call)) = resumed
            .prepare_call(
                "memory_agents",
                json!({"action":"update"}).as_object().cloned(),
                &meta,
            )
            .await
        else {
            panic!("a pending grant should not leave a cached busy refusal")
        };
        assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
        assert_eq!(fixture.count("/register"), 1);
        resumed.close().await;
    }
}

async fn cancel_at_retry(
    board: &Arc<Board>,
    reply: &mut fixture::ResponseGate,
) -> Arc<super::adapter::AttachmentRecovery> {
    let call = {
        let board = board.clone();
        tokio::spawn(async move { enter_thread(&board).await })
    };
    reply.wait().await;
    call.abort();
    assert!(matches!(call.await, Err(error) if error.is_cancelled()));
    let entry = board.threads.lock().await.get(BANK).unwrap().clone();
    entry.lock().await.recovery.clone()
}

async fn wait_for_retry_reply(recovery: &super::adapter::AttachmentRecovery) {
    tokio::time::timeout(SOON, async {
        while !recovery.reply_finished().await {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the owned retry did not receive its released reply");
}

#[tokio::test]
async fn an_ordinary_call_recovers_a_finished_retry_without_waiting_for_an_unfinished_one() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    previous.close().await;
    fixture.answer(
        "attach",
        Answer::json(400, json!({"error":"attachment_busy"})),
    );
    let (answer, mut reply) = Answer::json(200, json!({"generation":3})).gated();
    fixture.answer("attach", answer);
    let resumed = codex_board(&fixture, &home, |_| {}).await;
    let recovery = cancel_at_retry(&resumed, &mut reply).await;
    let meta = json!({"threadId":BANK});

    let Ok(Ok(super::Preparation::Forward(call))) = tokio::time::timeout(
        Duration::from_secs(2),
        resumed.prepare_call("memory_search", None, &meta),
    )
    .await
    else {
        panic!("ordinary memory waited for the held retry")
    };
    assert!(!call.operation.headers.contains_key("x-pl-agent"));
    assert_eq!(fixture.count("/attach"), 3);

    reply.release();
    wait_for_retry_reply(&recovery).await;
    fixture.answer("attachment", Answer::json(200, json!({"generation":3})));
    let Ok(super::Preparation::Forward(call)) =
        resumed.prepare_call("memory_search", None, &meta).await
    else {
        panic!("ordinary memory was refused after the grant")
    };
    assert_eq!(
        call.operation
            .headers
            .get("x-pl-agent")
            .and_then(|agent| agent.to_str().ok()),
        Some("fixture-agent")
    );
    assert_eq!(fixture.count("/register"), 1);
    assert_eq!(fixture.count("/attach"), 3);
    assert_eq!(fixture.count("/attachment"), 1);
    resumed.close().await;
}

#[tokio::test]
async fn an_expired_retry_cannot_strand_a_fresh_grant_during_shutdown() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    previous.close().await;
    fixture.answer(
        "attach",
        Answer::json(400, json!({"error":"attachment_busy"})),
    );
    let (answer, mut reply) = Answer::json(200, json!({"generation":3,"lease_until":1})).gated();
    fixture.answer("attach", answer);
    let resumed = codex_board(&fixture, &home, |options| options.timing.local_step = LONG).await;
    let recovery = cancel_at_retry(&resumed, &mut reply).await;
    reply.release();
    wait_for_retry_reply(&recovery).await;
    fixture.answer(
        "attachment",
        Answer::json(400, json!({"error":"stale_attachment"})),
    );
    fixture.answer("attach", Answer::json(200, json!({"generation":4})));

    // The digest queue holds setup after attach commits and before the
    // registry can install the adapter. The ordinary call must bypass it.
    let digest = home.0.join("digests").join(digest_name());
    let (held, running, release) = gated_job(&digest, || ());
    drop(held);
    running.await.unwrap();
    let queued = state::slow_disk::queued(&digest);
    let wait_for_setup = || async {
        tokio::time::timeout(SOON, async {
            while state::slow_disk::queued(&digest) == queued {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the granted attach did not reach adapter setup");
    };
    let mut search = {
        let resumed = resumed.clone();
        tokio::spawn(async move {
            resumed
                .prepare_call("memory_search", None, &json!({"threadId":BANK}))
                .await
        })
    };
    let result = tokio::select! {
        result = &mut search => Some(result.unwrap()),
        _ = wait_for_setup() => None,
    };

    let (forwarded, pending) = if let Some(result) = result {
        let Ok(super::Preparation::Forward(call)) = result else {
            panic!("ordinary memory was refused")
        };
        let snapshot = resumed.runtime.provider.snapshot().unwrap();
        let session = resumed
            .runtime
            .session
            .headers(&snapshot, Some(BANK))
            .unwrap();
        assert!(
            call.operation.headers == session,
            "ordinary memory must use session headers after expiry"
        );
        assert_eq!(fixture.count("/attach"), 3);
        let board_call = {
            let resumed = resumed.clone();
            tokio::spawn(async move {
                resumed
                    .prepare_call(
                        "memory_agents",
                        json!({"action":"update"}).as_object().cloned(),
                        &json!({"threadId":BANK}),
                    )
                    .await
            })
        };
        wait_for_setup().await;
        (true, board_call)
    } else {
        // The previous code reaches setup through the ordinary call.
        (false, search)
    };

    let closing = {
        let resumed = resumed.clone();
        tokio::spawn(async move { resumed.close().await })
    };
    let interrupted = tokio::time::timeout(SOON, pending).await.unwrap().unwrap();
    if forwarded {
        assert_eq!(
            interrupted.err().unwrap().data.unwrap()["operation_outcome"],
            "not_dispatched"
        );
    }
    drop(release);
    tokio::time::timeout(SOON, closing).await.unwrap().unwrap();
    let detached_generation = fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .rfind(|request| request.path.ends_with("/detach"))
        .map(|request| request.body["generation"].clone());
    assert!(
        forwarded,
        "ordinary memory issued a fresh attach and blocked in setup. Shutdown detached generation {detached_generation:?} instead of 4"
    );
    assert_eq!(detached_generation, Some(json!(4)));

    let next = codex_board(&fixture, &home, |_| {}).await;
    let adapter = enter_thread(&next).await.unwrap();
    let snapshot = next.runtime.provider.snapshot().unwrap();
    assert_eq!(
        adapter.instance_headers(&snapshot).await.unwrap()["x-pl-agent"],
        "fixture-agent"
    );
    assert_eq!(fixture.count("/register"), 1);
    next.close().await;
}

#[tokio::test]
async fn a_late_busy_reply_uses_the_cooldown_until_the_next_attachment_attempt() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    let busy = || Answer::json(400, json!({"error":"attachment_busy"}));
    fixture.answer("attach", busy());
    let (answer, mut reply) = busy().gated();
    fixture.answer("attach", answer);
    let resumed = codex_board(&fixture, &home, |options| {
        options.timing.registry_retry = Duration::from_secs(10);
    })
    .await;
    let recovery = cancel_at_retry(&resumed, &mut reply).await;
    reply.release();
    wait_for_retry_reply(&recovery).await;

    let meta = json!({"threadId":BANK});
    let Ok(super::Preparation::Forward(list)) =
        resumed.prepare_call("memory_agents", None, &meta).await
    else {
        panic!("a busy attachment should still return the reduced list")
    };
    assert!(!list.operation.headers.contains_key("x-pl-agent"));
    let hint = resumed
        .finish_call(&list, &mut rmcp::model::CallToolResult::success(vec![]))
        .await
        .unwrap();
    assert!(hint.contains("attachment_busy"));
    let error = resumed
        .prepare_call(
            "memory_message",
            Some(json!({"action":"receive"}).as_object().unwrap().clone()),
            &meta,
        )
        .await
        .err()
        .expect("receive must be refused while a competing attachment still holds the lease");
    assert_eq!(error.data.unwrap()["operation_outcome"], "not_dispatched");
    assert_eq!(fixture.count("/attach"), 3);

    previous.close().await;
    // Advance just the recorded failure time beyond the cache period.
    let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
    entry.lock().await.retry.as_mut().unwrap().failed_at -= resumed.options.timing.registry_retry;
    enter_thread(&resumed).await.unwrap();
    assert_eq!(fixture.count("/attach"), 4);
    assert_eq!(fixture.count("/register"), 1);
    resumed.close().await;
}

#[tokio::test]
async fn a_cancelled_ordinary_attach_allows_the_next_board_call_after_detach() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();

    let resumed = codex_board(&fixture, &home, |options| {
        options.timing.registry_retry = LONG;
    })
    .await;
    cancel_ordinary_attach_with_late_busy(&fixture, &resumed).await;
    previous.close().await;
    assert_eq!(fixture.count("/detach"), 1);

    let meta = json!({"threadId":BANK});
    let Ok(super::Preparation::Forward(list)) =
        resumed.prepare_call("memory_agents", None, &meta).await
    else {
        panic!("the next board list was refused")
    };
    assert!(
        list.operation.headers.contains_key("x-pl-agent"),
        "the next board list was reduced after the cancelled search and predecessor detach"
    );
    assert_eq!(list.operation.headers["x-pl-agent"], "fixture-agent");
    assert_eq!(fixture.count("/attach"), 3);
    assert_eq!(fixture.count("/register"), 1);
    resumed.close().await;
}

async fn cancel_ordinary_attach_with_late_busy(
    fixture: &Fixture,
    resumed: &Arc<Board>,
) -> Arc<super::adapter::AttachmentRecovery> {
    let (busy, mut reply) = Answer::json(400, json!({"error":"attachment_busy"})).gated();
    fixture.answer("attach", busy);
    let resumed_call = resumed.clone();
    let ordinary = tokio::spawn(async move {
        resumed_call
            .prepare_call("memory_search", None, &json!({"threadId":BANK}))
            .await
    });
    reply.wait().await;
    ordinary.abort();
    assert!(matches!(ordinary.await, Err(error) if error.is_cancelled()));
    let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
    let recovery = entry.lock().await.recovery.clone();
    reply.release();
    wait_for_retry_reply(&recovery).await;
    recovery
}

#[tokio::test]
async fn a_slow_first_reattach_leaves_time_for_the_reduced_roster() {
    for granted in [false, true] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let previous = codex_board(&fixture, &home, |_| {}).await;
        enter_thread(&previous).await.unwrap();
        let resumed = codex_board(&fixture, &home, |options| {
            options.timing.startup = LONG;
            options.timing.registry_retry = LONG;
        })
        .await;
        let recovery = cancel_ordinary_attach_with_late_busy(&fixture, &resumed).await;
        if granted {
            previous.close().await;
        }

        let answer = if granted {
            Answer::json(200, json!({"generation":3}))
        } else {
            Answer::json(400, json!({"error":"attachment_busy"}))
        };
        let (answer, mut reply) = answer.gated();
        fixture.answer("attach", answer);
        let meta = json!({"threadId":BANK});
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let list = resumed.prepare_call_before("memory_agents", None, &meta, Some(deadline));
        tokio::pin!(list);
        tokio::select! {
            _ = reply.wait() => {}
            _ = &mut list => panic!("the roster returned before it tried to reattach"),
        }
        // The first request is held until we release it. Move into the
        // one-second reserve for forwarding without running out the
        // request's own deadline or relying on the fixture's reply speed.
        tokio::time::pause();
        let forward_by = deadline - Duration::from_millis(250);
        let prepared = tokio::time::timeout_at(forward_by, &mut list).await;
        tokio::time::resume();
        let Ok(Ok(super::Preparation::Forward(list))) = prepared else {
            panic!("the first reattach consumed the roster's forwarding reserve");
        };
        assert!(!list.operation.headers.contains_key("x-pl-agent"));
        let hint = resumed
            .finish_call(&list, &mut rmcp::model::CallToolResult::success(vec![]))
            .await
            .unwrap();
        assert!(hint.contains("still being checked"));
        assert_eq!(fixture.count("/attach"), 3);

        reply.release();
        wait_for_retry_reply(&recovery).await;
        if granted {
            resumed.close().await;
            let generation = fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .rfind(|request| request.path.ends_with("/detach"))
                .map(|request| request.body["generation"].clone());
            assert_eq!(generation, Some(json!(3)));
            assert_eq!(fixture.count("/attach"), 3);
        } else {
            let refused = resumed
                .prepare_call("memory_message", None, &meta)
                .await
                .err()
                .expect("receive must be refused while the predecessor still owns the lease");
            let data = refused.data.unwrap();
            assert_eq!(data["operation_outcome"], "not_dispatched");
            assert!(data["hint"].as_str().unwrap().contains("attachment_busy"));
            assert_eq!(fixture.count("/attach"), 3);

            previous.close().await;
            let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
            entry.lock().await.retry.as_mut().unwrap().failed_at -= LONG;
            let adapter = enter_thread(&resumed).await.unwrap();
            let snapshot = resumed.runtime.provider.snapshot().unwrap();
            assert_eq!(
                adapter.instance_headers(&snapshot).await.unwrap()["x-pl-agent"],
                "fixture-agent"
            );
            assert_eq!(fixture.count("/attach"), 4);
            resumed.close().await;
        }
        assert_eq!(fixture.count("/register"), 1);
    }
}

#[cfg(feature = "codex-delivery")]
async fn resume_with_slow_delivery(
    fixture: &Fixture,
    home: &Home,
) -> (
    Arc<Board>,
    tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>>,
    tokio::task::JoinHandle<()>,
) {
    use super::Preparation;
    use futures::{SinkExt, StreamExt};
    use tokio::sync::{mpsc, oneshot};
    use tokio_tungstenite::tungstenite::Message;

    let previous = codex_board(fixture, home, |_| {}).await;
    enter_thread(&previous).await.unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let (checking, checks) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
    let bridge = tokio::spawn(async move {
        let mut first = true;
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: serde_json::Value = serde_json::from_str(&text).unwrap();
                let result = match request["method"].as_str() {
                    Some("initialize") => json!({}),
                    Some("initialized") => continue,
                    Some("thread/loaded/list") => {
                        if !std::mem::take(&mut first) {
                            let (release, waiting) = oneshot::channel();
                            checking.send(release).unwrap();
                            if waiting.await.is_err() {
                                break;
                            }
                        }
                        json!({"data":[BANK]})
                    }
                    method => panic!("unexpected fixture bridge request {method:?}"),
                };
                if socket
                    .send(Message::Text(
                        json!({
                            "jsonrpc":"2.0", "id":request["id"], "result":result,
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    });

    let resumed = codex_board(fixture, home, |options| {
        options.wake = true;
        options.delivery_url = Some(endpoint);
        options.delivery_token = Some("fictional-host-token".into());
    })
    .await;
    fixture.answer(
        "attach",
        Answer::json(400, json!({"error":"attachment_busy"})),
    );
    let meta = json!({"threadId":BANK});
    let Preparation::Forward(ordinary) = resumed
        .prepare_call("memory_search", None, &meta)
        .await
        .unwrap()
    else {
        panic!("recall must remain available");
    };
    assert!(!ordinary.operation.headers.contains_key("x-pl-agent"));
    assert_eq!(fixture.count("/attach"), 2);
    previous.close().await;
    assert_eq!(fixture.count("/detach"), 1);
    (resumed, checks, bridge)
}

#[cfg(feature = "codex-delivery")]
#[tokio::test]
async fn slow_optional_delivery_cannot_starve_a_saved_board_attachment() {
    use super::Preparation;

    let fixture = Fixture::new(0);
    let home = Home::new();
    let (resumed, mut checks, bridge) = resume_with_slow_delivery(&fixture, &home).await;
    let meta = json!({"threadId":BANK});
    let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
    let mut lists = Vec::new();
    let mut verifications = 0;
    for _ in 0..2 {
        // A remaining refusal is older than the normal five-second cooldown.
        if let Some(retry) = entry.lock().await.retry.as_mut() {
            retry.failed_at -= Duration::from_secs(6);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let prepare = tokio::time::timeout_at(
            deadline,
            resumed.prepare_call_before("memory_agents", None, &meta, Some(deadline)),
        );
        tokio::pin!(prepare);
        let prepared = tokio::select! {
            prepared = &mut prepare => prepared,
            Some(release) = checks.recv() => {
                verifications += 1;
                // A valid verification arrives after the roster cutoff but
                // with time left under the full caller deadline.
                tokio::select! {
                    prepared = &mut prepare => prepared,
                    _ = tokio::time::sleep_until(deadline - Duration::from_millis(750)) => {
                        let _ = release.send(());
                        prepare.await
                    }
                }
            }
        };
        let Ok(Ok(Preparation::Forward(list))) = prepared else {
            panic!("short list must forward within its deadline");
        };
        lists.push((
            list.operation.headers.get("x-pl-agent").cloned(),
            fixture.count("/attach"),
        ));
    }

    // Control: if both short calls starved, the same saved address must
    // still attach when the valid bridge verification is allowed to finish.
    let recover = resumed.prepare_call("memory_message", None, &meta);
    tokio::pin!(recover);
    let received = tokio::time::timeout(SOON, async {
        tokio::select! {
            received = &mut recover => received,
            Some(release) = checks.recv() => {
                let _ = release.send(());
                recover.await
            }
        }
    })
    .await
    .unwrap();
    let Preparation::Forward(receive) = received.unwrap() else {
        panic!("receive must recover with the saved identity");
    };
    assert_eq!(receive.operation.headers["x-pl-agent"], "fixture-agent");
    assert_eq!(fixture.count("/register"), 1);
    assert_eq!(fixture.count("/attach"), 3);
    resumed.close().await;
    bridge.abort();
    assert_eq!(
        lists,
        vec![
            (
                Some(reqwest::header::HeaderValue::from_static("fixture-agent")),
                3
            );
            2
        ],
        "short lists after detach must attach once and use the saved identity; slow verifications: {verifications}"
    );
}

#[cfg(feature = "codex-delivery")]
#[tokio::test]
async fn pull_grants_keep_the_short_roster_budget_through_installation() {
    use super::Preparation;

    for (late, recall) in [(false, false), (false, true), (true, false), (true, true)] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let (resumed, mut checks, bridge) = resume_with_slow_delivery(&fixture, &home).await;
        let meta = json!({"threadId":BANK});
        let grant = || Answer::json(200, json!({"generation":3}));
        let (answer, mut held) = grant().gated();
        fixture.answer("attach", answer);
        let short_list = || async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            tokio::time::timeout_at(
                deadline,
                resumed.prepare_call_before("memory_agents", None, &meta, Some(deadline)),
            )
            .await
        };
        let clock = ManualClock::pause();
        let first = short_list();
        tokio::pin!(first);
        let release = tokio::select! {
            result = &mut first => panic!("the fixture bridge never tried to verify: {}", result.is_ok()),
            release = checks.recv() => release.unwrap(),
        };
        // With a 3 s caller deadline, stop waiting for the bridge after 1 s.
        tokio::time::advance(Duration::from_millis(1001)).await;
        tokio::select! {
            _ = held.wait() => {}
            _ = &mut first => panic!("the first short list did not attempt a pull attach"),
        }
        if late {
            // Keep the attach outstanding beyond the 2 s roster cutoff.
            tokio::time::advance(Duration::from_secs(1)).await;
        } else {
            held.release();
        }
        let Ok(Ok(Preparation::Forward(list))) = first.await else {
            panic!("the first short list must forward");
        };
        drop(release);
        assert_eq!(list.operation.headers.contains_key("x-pl-agent"), !late);
        assert_eq!(fixture.count("/attach"), 3);
        if late {
            assert_pending_list(&resumed, &list).await;
            let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
            let recovery = entry.lock().await.recovery.clone();
            assert!(recovery.awaiting_reply().await);
            drop(clock);
            held.release();
            wait_for_retry_reply(&recovery).await;
            if recall {
                fixture.answer("attachment", grant());
            }
            fixture.answer(
                "attachment",
                Answer::json(
                    200,
                    json!({"generation":3,"wake_enabled":false,"lease_remaining":60}),
                ),
            );
            fixture.answer("heartbeat", grant());
        } else {
            drop(clock);
        }
        let clock = ManualClock::pause();
        if recall {
            let Preparation::Forward(read) = resumed
                .prepare_call("memory_search", None, &meta)
                .await
                .unwrap()
            else {
                panic!("ordinary recall must forward");
            };
            assert_eq!(read.operation.headers["x-pl-agent"], "fixture-agent");
            assert_eq!(fixture.count("/attach"), 3, "recall sent a fresh attach");
        }

        for _ in 0..2 {
            let list = short_list();
            tokio::pin!(list);
            let prepared = tokio::select! {
                prepared = &mut list => prepared,
                Some(_) = checks.recv() => panic!("a current pull grant must not need bridge verification"),
            };
            let Ok(Ok(Preparation::Forward(list))) = prepared else {
                panic!("missing roster after pull grant, late={late}, recall={recall}");
            };
            assert_eq!(list.operation.headers["x-pl-agent"], "fixture-agent");
        }

        let Preparation::Forward(update) = resumed
            .prepare_call_before(
                "memory_agents",
                json!({"action":"update"}).as_object().cloned(),
                &meta,
                Some(tokio::time::Instant::now() + Duration::from_secs(3)),
            )
            .await
            .unwrap()
        else {
            panic!("identity-bound update must forward");
        };
        assert_eq!(update.operation.headers["x-pl-agent"], "fixture-agent");
        assert_eq!(fixture.count("/register"), 1);
        assert_eq!(fixture.count("/attach"), 3);
        drop(clock);
        resumed.close().await;
        bridge.abort();
        let requests = fixture.requests.lock().unwrap();
        let mut pulls = requests
            .iter()
            .filter(|request| request.path.ends_with("/attach"))
            .skip(1);
        let saved_attachment = &pulls.next().unwrap().body["attachment_id"];
        for attach in pulls {
            assert_eq!(&attach.body["attachment_id"], saved_attachment);
        }
        let detached = requests
            .iter()
            .rfind(|request| request.path.ends_with("/detach"))
            .unwrap();
        assert_eq!(detached.body["generation"], 3);
    }
}

#[tokio::test]
async fn slow_pull_replies_leave_a_current_grant_ready_to_install() {
    use super::Preparation;

    let fixture = Fixture::new(0);
    let home = Home::new();
    let previous = codex_board(&fixture, &home, |_| {}).await;
    enter_thread(&previous).await.unwrap();
    let resumed = codex_board(&fixture, &home, |_| {}).await;
    fixture.answer(
        "attach",
        Answer::json(400, json!({"error":"attachment_busy"})),
    );
    let meta = json!({"threadId":BANK});
    let Preparation::Forward(ordinary) = resumed
        .prepare_call("memory_search", None, &meta)
        .await
        .unwrap()
    else {
        panic!("ordinary recall should forward during contention");
    };
    assert!(!ordinary.operation.headers.contains_key("x-pl-agent"));
    previous.close().await;
    assert_eq!(fixture.count("/detach"), 1);
    let (grant, mut attach) = Answer::json(200, json!({"generation":3})).gated();
    fixture.answer("attach", grant);
    fixture.answer(
        "attachment",
        Answer::json(
            200,
            json!({"generation":3,"wake_enabled":false,"lease_remaining":60}),
        ),
    );
    fixture.answer("heartbeat", Answer::json(200, json!({"generation":3})));

    let prepare = |arguments| {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        tokio::time::timeout_at(
            deadline,
            resumed.prepare_call_before("memory_agents", arguments, &meta, Some(deadline)),
        )
    };
    let clock = ManualClock::pause();
    let first = prepare(None);
    tokio::pin!(first);
    tokio::select! {
        _ = attach.wait() => {}
        _ = &mut first => panic!("the first roster did not attempt an attach"),
    }
    tokio::time::advance(Duration::from_millis(751)).await;
    let Ok(Ok(Preparation::Forward(list))) = first.await else {
        panic!("the pending initial attach should still leave time to send a roster");
    };
    assert_pending_list(&resumed, &list).await;
    assert_eq!(fixture.count("/attach"), 3);
    let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
    let recovery = entry.lock().await.recovery.clone();
    assert!(recovery.awaiting_reply().await);
    tokio::time::advance(Duration::from_millis(199)).await;
    drop(clock);
    attach.release();
    wait_for_retry_reply(&recovery).await;

    // The next cutoff can expire during context validation, after the
    // attach reply has settled. The grant is still available to install.
    let clock = ManualClock::pause();
    let (context, mut validation) =
        Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"})).gated();
    fixture.answer("context", context);
    let second = prepare(None);
    tokio::pin!(second);
    tokio::select! {
        _ = validation.wait() => {}
        _ = &mut second => panic!("recovery skipped context validation"),
    }
    tokio::time::advance(Duration::from_millis(751)).await;
    let Ok(Ok(Preparation::Forward(list))) = second.await else {
        panic!("the interrupted validation must leave time for a reduced roster");
    };
    assert_pending_list(&resumed, &list).await;
    assert!(!recovery.awaiting_reply().await);
    assert_eq!(fixture.count("/attach"), 3);
    validation.release();

    for _ in 0..2 {
        let Ok(Ok(Preparation::Forward(list))) = prepare(None).await else {
            panic!("the short list must have time to forward");
        };
        assert_eq!(list.operation.headers["x-pl-agent"], "fixture-agent");
        assert_eq!(fixture.count("/attach"), 3, "the grant was already owned");
    }
    let updated = prepare(json!({"action":"update"}).as_object().cloned()).await;
    let dispatched = matches!(updated, Ok(Ok(Preparation::Forward(call)))
        if call.operation.headers.get("x-pl-agent").is_some_and(|id| id == "fixture-agent"));
    assert!(dispatched, "identity-bound update must forward");
    assert_eq!(fixture.count("/attach"), 3);
    drop(clock);
    resumed.close().await;
    assert_eq!(fixture.count("/register"), 1);
    let detached = fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|request| request.path.ends_with("/detach"))
        .unwrap()
        .body["generation"]
        .clone();
    assert_eq!(detached, json!(3));
}

#[tokio::test]
async fn installation_cannot_reuse_a_grant_the_daemon_no_longer_confirms() {
    for (status, lookup, new_grant) in [
        (400, json!({"error":"unknown_coordination_action"}), true),
        (403, json!({"error":"unknown_coordination_action"}), false),
        (400, json!({"error":"stale_attachment"}), true),
        (403, json!({"error":"invalid_credential"}), false),
        (
            200,
            json!({"generation":3,"wake_enabled":false,"lease_remaining":0}),
            true,
        ),
    ] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let resumed = codex_board(&fixture, &home, |_| {}).await;
        let (answer, mut gate) = Answer::json(200, json!({"generation":3})).gated();
        fixture.answer("attach", answer);
        let recovery = cancel_at_retry(&resumed, &mut gate).await;
        gate.release();
        wait_for_retry_reply(&recovery).await;

        fixture.answer("attachment", Answer::json(status, lookup));
        if new_grant {
            fixture.answer("attach", Answer::json(200, json!({"generation":4})));
            enter_thread(&resumed).await.unwrap();
            assert_eq!(fixture.count("/attach"), 2);
            assert!(
                fixture
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|request| request.path.ends_with("/attach"))
                    .all(|request| {
                        let headers = request.headers.to_ascii_lowercase();
                        headers.contains("x-pl-agent: fixture-agent")
                            && headers.contains("x-pl-agent-key:")
                    })
            );
        } else {
            assert!(enter_thread(&resumed).await.is_err());
            assert_eq!(fixture.count("/attach"), 1);
        }
        assert_eq!(fixture.count("/attachment"), 1);
        resumed.close().await;
        let generation = fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|request| request.path.ends_with("/detach"))
            .unwrap()
            .body["generation"]
            .clone();
        assert_eq!(generation, if new_grant { json!(4) } else { json!(3) });
    }
}

#[tokio::test]
async fn install_proof_preserves_mail_hints_until_a_real_empty_heartbeat() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let resumed = codex_board(&fixture, &home, |_| {}).await;
    let (answer, mut gate) = Answer::json(200, json!({"generation":3})).gated();
    fixture.answer("attach", answer);
    let recovery = cancel_at_retry(&resumed, &mut gate).await;
    gate.release();
    wait_for_retry_reply(&recovery).await;
    let digest = home.0.join("digests").join(digest_name());
    let ring = digest.with_extension("ring");
    state::private_dir(digest.parent().unwrap()).unwrap();
    state::atomic_write(&digest, b"17\npending mail\n", None).unwrap();
    state::atomic_write(&ring, b"17\n", None).unwrap();
    let proof = Answer::json(
        200,
        json!({"generation":3,"wake_enabled":false,"lease_remaining":60}),
    );
    let (interrupted, mut checking) = proof.clone().gated();
    fixture.answer("attachment", interrupted);
    cancel_at_retry(&resumed, &mut checking).await;
    checking.release();
    assert_eq!(std::fs::read(&digest).unwrap(), b"17\npending mail\n");
    assert_eq!(std::fs::read(&ring).unwrap(), b"17\n");
    fixture.answer("attachment", proof);
    let (reply, mut beat) = Answer::json(200, json!({"generation":3,"pending_count":0})).gated();
    fixture.answer("heartbeat", reply);
    let _adapter = enter_thread(&resumed).await.unwrap();
    beat.wait().await;
    assert_eq!(std::fs::read(&digest).unwrap(), b"17\npending mail\n");
    assert_eq!(std::fs::read(&ring).unwrap(), b"17\n");
    assert!(digest.with_extension("agent").exists());
    beat.release();
    tokio::time::timeout(SOON, async {
        while ring.exists() || std::fs::read(&digest).unwrap() == b"17\npending mail\n" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fixture.count("/attach"), 1);
    resumed.close().await;
}

#[cfg(feature = "codex-delivery")]
#[tokio::test]
async fn expired_pull_verifies_delivery_for_its_replacement() {
    use super::Preparation;
    for (fast, busy, millis, cutoff) in [
        (true, true, 2500, 1500),
        (false, true, 2500, 1500),
        (true, false, 1500, 750),
        (false, false, 1500, 750),
        (true, false, 2200, 1200),
    ] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let (resumed, mut checks, bridge) = resume_with_slow_delivery(&fixture, &home).await;
        let meta = json!({"threadId":BANK});
        let bridge_cutoff = cutoff / 2;
        let list = || async {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(millis);
            resumed
                .prepare_call_before("memory_agents", None, &meta, Some(deadline))
                .await
                .unwrap()
        };
        let (answer, mut gate) = Answer::json(200, json!({"generation":3})).gated();
        fixture.answer("attach", answer);
        let clock = ManualClock::pause();
        let first = list();
        tokio::pin!(first);
        let held = tokio::select! {
            _ = &mut first => panic!("missing initial bridge check"),
            held = checks.recv() => held.unwrap(),
        };
        tokio::time::advance(Duration::from_millis(bridge_cutoff + 1)).await;
        tokio::select! {
            _ = gate.wait() => {}
            _ = &mut first => panic!("missing pull attach"),
        }
        tokio::time::advance(Duration::from_millis(cutoff - bridge_cutoff)).await;
        let Preparation::Forward(reduced) = first.await else {
            panic!("missing reduced list")
        };
        assert_pending_list(&resumed, &reduced).await;
        drop(held);
        let entry = resumed.threads.lock().await.get(BANK).unwrap().clone();
        let recovery = entry.lock().await.recovery.clone();
        assert!(recovery.awaiting_reply().await);
        drop(clock);
        gate.release();
        wait_for_retry_reply(&recovery).await;

        let stale = Answer::json(400, json!({"error":"stale_attachment"}));
        let mut lookup = if millis == 2200 {
            let (answer, gate) = stale.gated();
            fixture.answer("attachment", answer);
            Some(gate)
        } else {
            fixture.answer("attachment", stale);
            None
        };
        let mut busy_reply = if busy {
            // A temporary holder refuses the first replacement, then leaves
            // before the retry.
            let (answer, gate) = Answer::json(400, json!({"error":"attachment_busy"})).gated();
            fixture.answer("attach", answer);
            Some(gate)
        } else {
            None
        };
        fixture.answer("attach", Answer::json(200, json!({"generation":4})));
        let clock = ManualClock::pause();
        let started = tokio::time::Instant::now();
        let second = list();
        tokio::pin!(second);
        if let Some(gate) = lookup.as_mut() {
            tokio::select! {
                _ = gate.wait() => {}
                _ = &mut second => panic!("replacement skipped grant lookup"),
            }
            tokio::time::advance(Duration::from_millis(160)).await;
            gate.release();
        }
        let release = tokio::select! {
            _ = &mut second => panic!("replacement skipped bridge verification"),
            release = checks.recv() => release.unwrap(),
        };
        if fast {
            release.send(()).unwrap();
        } else {
            tokio::time::advance(Duration::from_millis(bridge_cutoff + 1)).await;
        }
        if let Some(gate) = busy_reply.as_mut() {
            tokio::select! {
                _ = gate.wait() => {}
                _ = &mut second => panic!("missing first replacement attach"),
            }
            gate.release();
            // The fixture sending the response is not enough. The shim
            // must consume busy before it can calculate the retry wait.
            tokio::select! {
                _ = async {
                    while recovery.awaiting_reply().await {
                        tokio::task::yield_now().await;
                    }
                } => {}
                _ = &mut second => panic!("replacement stopped before busy backoff"),
            }
            let backoff_until = if fast { 1001 } else { cutoff - 249 };
            tokio::time::advance(
                Duration::from_millis(backoff_until).saturating_sub(started.elapsed()),
            )
            .await;
        }
        let Preparation::Forward(full) = second.await else {
            panic!("missing full list")
        };
        assert!(
            full.operation.headers.contains_key("x-pl-agent"),
            "lost handoff: fast={fast}, busy={busy}"
        );
        assert_eq!(full.operation.headers["x-pl-agent"], "fixture-agent");
        assert_eq!(fixture.count("/attach"), if busy { 5 } else { 4 });
        enter_thread(&resumed).await.unwrap();
        assert_eq!(fixture.count("/register"), 1);
        let wake = fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|request| request.path.ends_with("/attach"))
            .unwrap()
            .body["wake_enabled"]
            .clone();
        assert_eq!(wake, json!(fast));
        drop(clock);
        resumed.close().await;
        bridge.abort();
        let requests = fixture.requests.lock().unwrap();
        let detached = requests
            .iter()
            .rfind(|request| request.path.ends_with("/detach"))
            .unwrap();
        assert_eq!(detached.body["generation"], 4);
    }
}

/// `Adapter::enter_within` with no start total, as a Codex thread enters.
async fn enter_within(
    config: super::adapter::Config,
    network: Duration,
    local: Duration,
) -> Result<Arc<Adapter>, Failure> {
    Adapter::enter_within(config, network, local, None).await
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

/// Hold `path`'s queue with a job that runs until released, marked as one
/// a wait already gave up on (`state::overran`), as after a write that
/// outlasted its bound: steps there are no longer waited for. Dropping the
/// returned release lets the job end.
async fn stuck_queue(path: &std::path::Path) -> std::sync::mpsc::Sender<()> {
    let (job, running, release) = gated_job(path, || ());
    drop(job);
    running.await.unwrap();
    state::overran(path);
    assert!(state::stuck(path));
    release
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

/// Wait until a write of `path` has started below a gated folder.
async fn write_started(path: &std::path::Path) {
    tokio::time::timeout(SOON, async {
        while state::slow_disk::writes(path) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no write of {} started", path.display()));
}

/// The first line of a digest file.
fn first_line(digest: &std::path::Path) -> String {
    std::fs::read_to_string(digest)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned()
}

// T1 (P1): with 1.2 s per write, a fresh Codex thread's three writes (the
// state save, the digest and `.agent`) outlast the 3 s startup budget that
// once covered the whole entry, and an accepted registration was reported
// as "Board registration stopped (timeout)". Each write fits the default
// 10 s step bound with room for a loaded runner's own fsyncs.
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

// T2 (point 3, group 1): a state save that is not finished within its
// bound stops registration as a failed save does, naming the step and the
// file. Here the save waits behind a job that already outlasted a wait on
// the state file's queue, so no healthy step has to beat a short bound; the
// wording of a save that ran its own bound out is `Late::clause`'s
// (`each_late_kind_says_what_happened`).
#[tokio::test]
async fn a_state_save_not_finished_in_its_bound_stops_registration_naming_step_and_file() {
    let name = "a_state_save_not_finished_in_its_bound_stops_registration_naming_step_and_file";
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
            line.contains(
                "is held up by a file job there that has run over 10 s; check that disk, then restart the session."
            ),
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
    let options = options(&runtime, &home, "1");
    assert!(options.state.is_none() && options.session_state_root);
    let path = identity::bound_state_path(
        &options.state_root,
        &runtime.url,
        options.host_session.as_deref().unwrap(),
    );
    let (register, held) = Answer::json(
        200,
        json!({"agent_id":"fixture-agent","credential":"fixture-agent-key"}),
    )
    .gated();
    fixture.answer("register", register);
    let attaching = tokio::spawn(Board::attach_options(runtime, options));
    // The state file was opened before the register request; its save
    // comes after the answer.
    fixture.wait_within("/register", 1, SOON).await;
    let _stuck = stuck_queue(&path).await;
    held.release();
    let board = tokio::time::timeout(SOON, attaching)
        .await
        .expect("the start waited for the stuck state queue")
        .unwrap();
    assert!(
        !matches!(board.status.lock().await.mode, Mode::Adapter(_)),
        "registered although its state save did not finish"
    );
    assert!(fixture.count("/register") == 1 && fixture.count("/attach") == 0);
    board.close().await;
}

// T3 (point 3, group 2): a digest or `.agent` write held up on its disk
// does not stop a registration the daemon accepted; it is reported once for
// the digest's queue (`.agent` waits behind the same job) and written by the
// first update after that job ends.
#[tokio::test]
async fn a_digest_write_held_up_is_reported_once_and_written_by_the_next_update() {
    let name = "a_digest_write_held_up_is_reported_once_and_written_by_the_next_update";
    if let Some(stderr) = child_stderr(name) {
        let digest = digest_name();
        assert_eq!(
            lines_with(
                &stderr,
                &format!("{digest} is held up by a file job there that has run over 10 s")
            ),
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
    let board = codex_board(&fixture, &home, |_| {}).await;
    let _counted = state::slow_disk::slow(&home.0.join("digests"), Duration::ZERO);
    let digest = board.config(Some(BANK), None).digest.unwrap();
    let stuck = stuck_queue(&digest).await;
    let adapter = tokio::time::timeout(SOON, enter_thread(&board))
        .await
        .expect("the entry waited for the stuck digest queue")
        .unwrap_or_else(|hint| panic!("the accepted registration was dropped: {hint}"));
    drop(stuck);
    state::drain(&digest).await;
    adapter.heartbeat().await.unwrap();
    state::drain(&digest).await;
    assert!(digest.exists() && digest.with_extension("agent").exists());
    assert_eq!(state::slow_disk::writes(&digest), 1);
    assert_eq!(state::slow_disk::writes(&digest.with_extension("agent")), 1);
    drop(adapter);
    board.close().await;
}

// T4 (point 4): a thread's entry cancelled by close while its digest write
// is held leaves no write to land after close: close waits for the writes
// the entry queued (within its bound), so they have landed when it returns.
#[tokio::test]
async fn close_drains_the_digest_writes_of_a_cancelled_entry() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |_| {}).await;
    let gate = state::slow_disk::gate(&home.0.join("digests"));
    let entering = tokio::spawn({
        let board = board.clone();
        async move { enter_thread(&board).await.map(|_| ()) }
    });
    // Close inside the digest write that follows the attach reply.
    let digest = board.config(Some(BANK), None).digest.unwrap();
    write_started(&digest).await;
    let closing = tokio::spawn({
        let board = board.clone();
        async move { board.close().await }
    });
    tokio::time::timeout(SOON, async {
        while !entering.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("close did not cancel the entry");
    gate.open();
    tokio::time::timeout(SOON, closing)
        .await
        .expect("close waited past the released write")
        .unwrap();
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
    assert!(
        closed.iter().any(|(name, _)| *name == digest_name()),
        "close returned before the held digest write landed: {closed:?}"
    );
    assert!(entering.await.unwrap().is_err());
    state::drain(&digest).await;
    assert_eq!(listing(), closed, "a digest-path write landed after close");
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
// stop line; the hint the call gets is unchanged. The attach answer is held
// for good, so the default 3 s budget runs out on it however slow the
// requests before it were.
#[tokio::test]
async fn a_network_timeout_names_the_step_the_daemon_did_not_answer() {
    let name = "a_network_timeout_names_the_step_the_daemon_did_not_answer";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("pseudolife-mcp: coordination unavailable; memory proxy remains active. Board registration stopped: the daemon did not answer the attach request within the 3 s registration budget; check it is reachable (pseudolife-mcp status), then restart the session."),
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
    let board = codex_board(&fixture, &home, |_| {}).await;
    let (attach, held) = Answer::json(
        200,
        serde_json::json!({"generation":1,"pending_count":1,"pending_preview":[]}),
    )
    .gated();
    fixture.answer("attach", attach);
    let hint = enter_thread(&board).await.err().unwrap();
    assert_eq!(
        hint,
        "Coordination: identity attachment timed out (timeout); saved state was preserved. Retry when the bank responds."
    );
    held.release();
    board.close().await;
}

// F5: the request that ran out of the deadline is named even when it is
// not the step's own: the bank check before attach (a fresh thread's third
// context request), whose answer is held.
#[tokio::test]
async fn a_network_timeout_names_the_request_in_flight() {
    let name = "a_network_timeout_names_the_request_in_flight";
    if let Some(stderr) = child_stderr(name) {
        assert!(
            stderr.contains("Board registration stopped: the daemon did not answer the context request within the 3 s registration budget;"),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |_| {}).await;
    let context = || Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}));
    fixture.answer("context", context());
    fixture.answer("context", context());
    let (third, held) = context().gated();
    fixture.answer("context", third);
    assert!(enter_thread(&board).await.is_err());
    assert_eq!(fixture.count("/attach"), 0);
    assert_eq!(fixture.count("/register"), 1);
    held.release();
    board.close().await;
}

// F7: a re-entry (here a pruned address) spends the same network deadline
// as the attempt that led to it: 3 s for the refused attach and 4.5 s for
// the new registration each fit a 7 s deadline, both together do not.
//
// A real wait: the deadline must run out. Each request also has its own 5 s
// limit (`request` in adapter.rs), so the register reply stays under it.
// That reply cannot come before 7.5 s (the fixture holds it 4.5 s after the
// request, which follows the 3 s attach), so that side has no race; the
// register request has the 4 s from the attach reply to the deadline to be
// sent, and its count says it was. The fixture's delays are server-side
// sleeps (tests/board_fixture.rs).
#[tokio::test]
async fn a_re_entry_shares_the_one_network_deadline() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let config = adapter_config(&fixture, &home);
    Adapter::enter(config.clone()).await.unwrap().close().await;
    fixture.answer(
        "attach",
        Answer::json(404, json!({"error":"instance_not_found"})).delayed(Duration::from_secs(3)),
    );
    fixture.answer(
        "register",
        Answer::json(200, json!({"agent_id":"fixture-agent","credential":"k2"}))
            .delayed(Duration::from_millis(4500)),
    );
    let failure = match enter_within(config, Duration::from_secs(7), LONG).await {
        Ok(_) => panic!("the re-entry got a deadline of its own"),
        Err(failure) => failure,
    };
    assert!(failure.network_timeout(), "{failure:?}");
    assert_eq!(fixture.count("/register"), 2);
}

// F2: close never hangs on a disk: behind a job that already outlasted a
// wait on the digest's queue, it does not wait at all, and says once what
// becomes of its removal.
#[tokio::test]
async fn close_behind_a_stuck_digest_job_returns_without_waiting() {
    let name = "close_behind_a_stuck_digest_job_returns_without_waiting";
    if let Some(stderr) = child_stderr(name) {
        assert_eq!(
            lines_with(&stderr, "while this session closed, a board file job in"),
            1,
            "{stderr}"
        );
        let key = identity::hex_hash(BANK);
        assert!(
            stderr.contains(&format!("had already run over 60 s, so close did not wait for it; the removal of this session's files there ({key}.txt, {key}.seen, {key}.ring, {key}.turn, {key}.agent) is queued behind it and runs once it ends, unless this process exits first, which leaves them as a killed shim would: the session's next start numbers its digest above them and rewrites {key}.txt, {key}.agent; the removal of its subagent markers finished. Fix: check that disk.")),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |options| {
        options.timing.local_step = LONG;
    })
    .await;
    let adapter = enter_thread(&board).await.unwrap();
    drop(adapter);
    let digest = board.config(Some(BANK), None).digest.unwrap();
    let _stuck = stuck_queue(&digest).await;
    tokio::time::timeout(SOON, board.close())
        .await
        .expect("close waited for a stuck disk");
}

// F6: close's line says what happened to its removal for each way its wait
// ended, and never that it took a time it did not wait.
#[test]
fn each_late_kind_says_what_happened() {
    use super::adapter::{Closing, Late, Removal, close_line};
    let queue = std::path::Path::new("/digests/k.txt");
    let bound = Duration::from_secs(10);
    let line = |late| close_line(queue, late, Closing::Writes);
    let over = line(Late::Over(bound));
    assert_eq!(
        over,
        "pseudolife-mcp: while this session closed, a board file job in /digests was still running after the 10 s close waits; anything a cancelled registration queued behind it there runs once it ends, unless this process exits first, which drops it. Fix: check that disk."
    );
    // Condition 3: close's own removal names the files a give-up may leave,
    // those it removes only while they name this session, what the next
    // start rewrites, and how far it and the subagent markers' removal got:
    // a removal still queued is dropped at exit, one running is joined.
    let files = |names: &[&str]| {
        names
            .iter()
            .map(|name| queue.with_file_name(name))
            .collect::<Vec<_>>()
    };
    let (always, own, rewritten) = (
        files(&["k.txt", "k.seen", "k.ring", "k.turn"]),
        files(&["k.agent", "k.t3"]),
        files(&["k.txt", "k.agent", "k.t3"]),
    );
    let removal = |late, removal, markers| {
        close_line(
            queue,
            late,
            Closing::Files {
                always: &always,
                own: &own,
                rewritten: &rewritten,
                removal,
                markers,
            },
        )
    };
    assert_eq!(
        removal(Late::Behind(bound), Removal::Queued, Some(true)),
        "pseudolife-mcp: while this session closed, a board file job in /digests had already run over 10 s, so close did not wait for it; the removal of this session's files there (k.txt, k.seen, k.ring, k.turn, and k.agent, k.t3 while they name this session) is queued behind it and runs once it ends, unless this process exits first, which leaves them as a killed shim would: the session's next start numbers its digest above them and rewrites k.txt, k.agent, k.t3; the removal of its subagent markers finished. Fix: check that disk."
    );
    // Review item 1: the removal is itself the job that ran over, so the
    // exit joins it and its files go; nothing is left for the next start.
    assert_eq!(
        removal(Late::Over(bound), Removal::Running, None),
        "pseudolife-mcp: while this session closed, a board file job in /digests was still running after the 10 s close waits; that job is the removal of this session's files there (k.txt, k.seen, k.ring, k.turn, and k.agent, k.t3 while they name this session), which finishes before this process exits: the exit waits for it on that disk if it must; the removal of its subagent markers is still running, and this process waits for it before it exits. Fix: check that disk."
    );
    assert!(
        removal(Late::Over(bound), Removal::Finished, Some(false)).ends_with("; the removal of this session's files there (k.txt, k.seen, k.ring, k.turn, and k.agent, k.t3 while they name this session) has finished since; the removal of its subagent markers finished without removing every marker it found. Fix: check that disk."),
        "{}",
        removal(Late::Over(bound), Removal::Finished, Some(false))
    );
    let behind = line(Late::Behind(bound));
    assert!(
        behind.contains("had already run over 10 s, so close did not wait for it;")
            && !behind.contains("took over"),
        "{behind}"
    );
    let spent = line(Late::Spent(Duration::from_secs(20)));
    assert!(
        spent
            .contains("did not finish within the 20 s this session's start allows its file steps;")
            && !spent.contains("took over"),
        "{spent}"
    );
    let file = std::path::Path::new("/agents/a.json");
    assert_eq!(
        Late::Over(bound).clause("writing", file),
        "writing /agents/a.json took over 10 s"
    );
    assert_eq!(
        Late::Behind(bound).clause("writing", file),
        "writing /agents/a.json is held up by a file job there that has run over 10 s"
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
    let gate = state::slow_disk::gate(&home.0);
    let attaches = fixture.count("/attach");
    // One unreadable bank check degrades delivery; the renew loop's
    // re-attach (after a 1 s backoff) gets a reply whose digest differs, so
    // its update writes the digest, which is held.
    fixture.answer("context", Answer::text(200, b"<html>proxy</html>"));
    fixture.answer(
        "attach",
        Answer::json(
            200,
            json!({"generation":1,"pending_count":2,"pending_preview":[]}),
        ),
    );
    assert!(!adapter.downgrade_to_pull().await);
    tokio::time::timeout(SOON, async {
        while fixture.count("/attach") == attaches || state::slow_disk::writes(&digest) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the recovering re-attach never wrote the digest");
    // Inside that write another call fails, recording a newer failure;
    // only then does the write end.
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
    gate.open();
    // A pass that wrongly cleared the failure makes no further attempt, so
    // this wait then ends on its timeout and the hint shows the clear.
    let _ = tokio::time::timeout(SOON, async {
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

// Finding 4: a failure recorded while the renew loop waits out its backoff
// is older than the re-attach that follows, so that re-attach clears it. The
// test runs on one thread: the loop reaches its backoff at the first yield
// after the first failure, before the second is recorded.
#[tokio::test(flavor = "current_thread")]
async fn a_failure_recorded_during_the_backoff_is_cleared_by_the_next_pass() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = Adapter::enter(adapter_config(&fixture, &home))
        .await
        .unwrap();
    let failure = || Failure {
        code: "transport_unavailable",
        status: None,
        binding: None,
        state_file: None,
        step: None,
        overrun: None,
    };
    // The first pass's re-attach is answered; any later one is held, so
    // only the first pass can clear the failures.
    let attaches = fixture.count("/attach");
    fixture.answer(
        "attach",
        Answer::json(
            200,
            json!({"generation":1,"pending_count":1,"pending_preview":[]}),
        ),
    );
    let (later, held) = Answer::json(
        200,
        json!({"generation":1,"pending_count":1,"pending_preview":[]}),
    )
    .gated();
    fixture.answer("attach", later);
    adapter.record_failure(failure()).await;
    tokio::task::yield_now().await;
    adapter.record_failure(failure()).await;
    tokio::time::timeout(SOON, async {
        loop {
            let degraded = adapter
                .deliver_hint()
                .await
                .is_some_and(|hint| hint.contains("degraded"));
            if fixture.count("/attach") > attaches && !degraded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the re-attach after the backoff did not clear the failure recorded during it");
    assert_eq!(fixture.count("/attach"), attaches + 1);
    held.release();
    adapter.close().await;
}

/// A Codex thread entered while its digest's queue is stuck, so the
/// watermark on disk cannot be read: `digest` holds "7" and `.seen` holds
/// `seen`, if any. Returns the release of the stuck job.
async fn entered_with_unknown_watermark(
    board: &Board,
    seen: Option<&str>,
) -> (Arc<Adapter>, std::sync::mpsc::Sender<()>) {
    let digest = board.config(Some(BANK), None).digest.unwrap();
    state::private_dir(digest.parent().unwrap()).unwrap();
    state::atomic_write(&digest, b"7\nan earlier digest\n", None).unwrap();
    if let Some(seen) = seen {
        state::atomic_write(&digest.with_extension("seen"), seen.as_bytes(), None).unwrap();
    }
    let stuck = stuck_queue(&digest).await;
    let adapter = tokio::time::timeout(SOON, enter_thread(board))
        .await
        .expect("the entry waited for the stuck digest queue")
        .unwrap();
    (adapter, stuck)
}

// Finding 3, scenario B (with F8): while the watermark on disk is unknown,
// in-band hints still come, but no digest or `.seen` is written in this
// process's own numbering; the update that reads the watermark numbers the
// digest above the hooks' and marks the hinted digest seen, so it is
// neither hinted again nor shown again by the hooks.
#[tokio::test]
async fn a_digest_hinted_while_the_watermark_is_unknown_is_not_delivered_again() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |_| {}).await;
    let digest = board.config(Some(BANK), None).digest.unwrap();
    let seen = digest.with_extension("seen");
    let (adapter, stuck) = entered_with_unknown_watermark(&board, None).await;
    assert!(
        adapter.deliver_hint().await.is_some(),
        "no in-band hint while the watermark was unknown"
    );
    drop(stuck);
    state::drain(&digest).await;
    assert_eq!(
        first_line(&digest),
        "7",
        "a digest numbered below the hooks' went out"
    );
    assert!(
        !seen.exists(),
        "a .seen mark numbered below the hooks' went out"
    );
    adapter.heartbeat().await.unwrap();
    state::drain(&digest).await;
    assert_eq!(first_line(&digest), "8");
    assert_eq!(std::fs::read_to_string(&seen).unwrap().trim(), "8");
    assert_eq!(
        adapter.deliver_hint().await,
        None,
        "the digest already hinted was hinted again"
    );
    drop(adapter);
    board.close().await;
}

// Finding 3, scenario A: a `.seen` mark on disk, in the hooks' numbering,
// is not compared with this process's own numbering while the watermark is
// unknown, nor after: the digest stays undelivered in `view` (what the
// doorbell reads) until it is hinted.
#[tokio::test]
async fn a_seen_mark_on_disk_does_not_cover_a_digest_numbered_while_unknown() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |_| {}).await;
    let digest = board.config(Some(BANK), None).digest.unwrap();
    let (adapter, stuck) = entered_with_unknown_watermark(&board, Some("5\n")).await;
    let view = adapter.view().await;
    assert!(
        view.delivered < view.watermark,
        "pending mail read as delivered while unknown: {} >= {}",
        view.delivered,
        view.watermark
    );
    drop(stuck);
    state::drain(&digest).await;
    adapter.heartbeat().await.unwrap();
    state::drain(&digest).await;
    assert_eq!(first_line(&digest), "8");
    let view = adapter.view().await;
    assert!(
        view.delivered < view.watermark,
        "pending mail read as delivered once known: {} >= {}",
        view.delivered,
        view.watermark
    );
    assert!(
        adapter.deliver_hint().await.is_some(),
        "a .seen mark from before this process hid its digest"
    );
    state::drain(&digest).await;
    assert_eq!(
        std::fs::read_to_string(digest.with_extension("seen"))
            .unwrap()
            .trim(),
        "8"
    );
    drop(adapter);
    board.close().await;
}

// F9: the listeners' records are read on their own queue, so a stuck job on
// the digest's (a `.ring` write) does not make the heartbeat send the lease
// as 0.
#[tokio::test]
async fn a_stuck_ring_write_does_not_hide_the_armed_lease_from_the_heartbeat() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    config.ring = true;
    let digest = config.digest.clone().unwrap();
    let adapter = enter_within(config, Duration::from_secs(3), LONG)
        .await
        .unwrap();
    let expiry = super::liveness::now() + 30.0;
    state::atomic_write(
        &digest.with_extension("wait-armed"),
        format!("token\n{expiry}\n").as_bytes(),
        None,
    )
    .unwrap();
    let _stuck = stuck_queue(&digest).await;
    tokio::time::timeout(SOON, adapter.heartbeat())
        .await
        .expect("the heartbeat waited for the stuck digest queue")
        .unwrap();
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

// Finding 2: updates while a job still holds the digest's queue past an
// earlier wait queue nothing there (no check, no write), while the mailbox
// and in-band hints keep up; the first update after the job ends writes the
// files current, also when the digest has not changed since.
#[tokio::test]
async fn updates_during_a_digest_stall_queue_nothing_and_the_next_catches_up() {
    use super::adapter::render_digest;
    let fixture = Fixture::new(0);
    let home = Home::new();
    let config = adapter_config(&fixture, &home);
    let digest = config.digest.clone().unwrap();
    let adapter = enter_within(config, Duration::from_secs(3), LONG)
        .await
        .unwrap();
    state::drain(&digest).await;
    let stuck = stuck_queue(&digest).await;
    for count in 2..=6 {
        fixture.heartbeat.lock().unwrap().push_back((
            200,
            json!({"generation":1,"pending_count":count,"pending_preview":[]}),
        ));
    }
    fixture.heartbeat.lock().unwrap().push_back((
        200,
        json!({"generation":1,"pending_count":6,"pending_preview":[]}),
    ));
    let before = state::slow_disk::queued(&digest);
    for _ in 2..=6 {
        tokio::time::timeout(SOON, adapter.heartbeat())
            .await
            .expect("a heartbeat waited for the stuck digest queue")
            .unwrap();
    }
    assert_eq!(
        state::slow_disk::queued(&digest),
        before,
        "jobs piled up behind the stuck one"
    );
    assert_eq!(adapter.deliver_hint().await, Some(render_digest(6, &[])));
    drop(stuck);
    state::drain(&digest).await;
    let before = state::slow_disk::queued(&digest);
    adapter.heartbeat().await.unwrap();
    state::drain(&digest).await;
    let caught_up = state::slow_disk::queued(&digest) - before;
    assert!(caught_up <= 5, "{caught_up} jobs to catch up");
    let written = std::fs::read_to_string(&digest).unwrap();
    assert!(
        written.ends_with(&format!("\n{}\n", render_digest(6, &[]))),
        "the digest file stayed behind: {written:?}"
    );
    assert!(digest.with_extension("agent").exists());
    adapter.close().await;
}

// F10 (1): a queue held by a job that already outlasted a wait costs the
// entry no wait at all, and one line.
#[tokio::test]
async fn a_stuck_digest_queue_costs_the_entry_no_wait_and_one_line() {
    let name = "a_stuck_digest_queue_costs_the_entry_no_wait_and_one_line";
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
        options.timing.local_step = LONG;
    })
    .await;
    let digest = board.config(Some(BANK), None).digest.unwrap();
    let _stuck = stuck_queue(&digest).await;
    let adapter = tokio::time::timeout(SOON, enter_thread(&board))
        .await
        .expect("the entry waited for the stuck digest queue")
        .unwrap_or_else(|hint| panic!("the accepted registration was dropped: {hint}"));
    drop(adapter);
    board.close().await;
}

/// A session start (`Board::attach`) with these local bounds, which must
/// return within [`SOON`] past `total`.
async fn hung_start(fixture: &Fixture, home: &Home, total: Duration) -> Arc<Board> {
    let runtime = runtime(fixture, false);
    let mut options = options(&runtime, home, "1");
    options.timing.local_step = LONG;
    options.timing.startup_local_total = total;
    tokio::time::timeout(total + SOON, Board::attach_options(runtime, options))
        .await
        .expect("the start waited past its total")
}

// F11 (a): a start whose digest disk hangs returns once its total for local
// steps runs out, not at a step's own bound; the digest steps it cut are
// reported once and land in the background once the disk answers.
#[tokio::test]
async fn a_start_on_a_hung_digest_disk_returns_at_its_total() {
    let name = "a_start_on_a_hung_digest_disk_returns_at_its_total";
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
    let gate = state::slow_disk::gate(&home.0.join("digests"));
    let board = hung_start(&fixture, &home, TOTAL).await;
    assert!(matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    gate.open();
    let digest = board.config(None, None).digest.unwrap();
    state::drain(&digest).await;
    assert!(digest.exists() && digest.with_extension("agent").exists());
    board.close().await;
}

// F11 (b): local steps that fit the total register inline, as before, with
// nothing reported.
#[tokio::test]
async fn a_start_within_its_total_registers_inline() {
    let name = "a_start_within_its_total_registers_inline";
    if let Some(stderr) = child_stderr(name) {
        assert!(!stderr.contains("Fix: check that disk"), "{stderr}");
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let delay = Duration::from_millis(250);
    let _state = state::slow_disk::slow(&home.0.join("agents"), delay);
    let _digests = state::slow_disk::slow(&home.0.join("digests"), delay);
    let runtime = runtime(&fixture, false);
    let board = Board::attach_options(runtime.clone(), options(&runtime, &home, "1")).await;
    assert!(matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    let digest = board.config(None, None).digest.unwrap();
    assert!(digest.exists() && digest.with_extension("agent").exists());
    board.close().await;
}

// F11 (c): a wait is cut at what is left of the start's total, not at its
// own bound; a cut wait does not mark its queue as stuck, and once the
// total is used up the next wait does not wait at all.
#[tokio::test]
async fn a_wait_is_cut_at_what_is_left_of_the_total() {
    use super::adapter::{Bound, Late, wait_local};
    let home = Home::new();
    let queue = home.0.join("queue");
    let total = Duration::from_secs(1);
    let bound = Bound::with_total(LONG, total);
    let (held, running, release) = gated_job(&queue, || ());
    running.await.unwrap();
    let cut = tokio::time::timeout(SOON, wait_local(&bound, &queue, held))
        .await
        .expect("the wait ran past the total");
    assert_eq!(cut.err(), Some(Late::Spent(total)));
    assert!(
        !state::stuck(&queue),
        "a wait cut by the total marked its queue"
    );
    let other = home.0.join("other");
    let (next, running, other_release) = gated_job(&other, || ());
    running.await.unwrap();
    let next = tokio::time::timeout(SOON, wait_local(&bound, &other, next))
        .await
        .expect("a wait with the total used up waited");
    assert_eq!(next.err(), Some(Late::Spent(total)));
    drop((release, other_release));
}

// F11 (d): one hung disk behind both the digest's and the T3 binding's
// queues still lets the start return at its total: the second queue's
// steps get what is left of it, nothing.
#[tokio::test]
async fn a_start_behind_hung_digest_and_binding_queues_returns_at_its_total() {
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
    options.timing.local_step = LONG;
    options.timing.startup_local_total = TOTAL;
    options.home = home.0.clone();
    options.host = super::host::Detected::Route {
        thread_id: "thread".into(),
        env: "env".into(),
    };
    let digest = home.0.join("digests").join(digest_name());
    let binding =
        super::host::binding_path(&super::host::bindings_root(&home.0), BANK, agent).unwrap();
    let (digest_job, digest_running, digest_release) = gated_job(&digest, || ());
    let (binding_job, binding_running, binding_release) = gated_job(&binding, || ());
    drop((digest_job, binding_job));
    digest_running.await.unwrap();
    binding_running.await.unwrap();
    let board = tokio::time::timeout(TOTAL + SOON, Board::attach_options(runtime, options))
        .await
        .expect("the start waited past its total");
    assert!(matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    drop((digest_release, binding_release));
    board.close().await;
}

// F11 (e): a state save cut by the start's total sends registration to the
// background retry, which has no total: it registers, and waits for its own
// digest write however long that is held, rather than cutting it.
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
    let state_gate = state::slow_disk::gate(&home.0.join("agents"));
    let digest_gate = state::slow_disk::gate(&home.0.join("digests"));
    let board = hung_start(&fixture, &home, TOTAL).await;
    assert!(!matches!(board.status.lock().await.mode, Mode::Adapter(_)));
    state_gate.open();
    let digest = board.config(None, None).digest.unwrap();
    write_started(&digest).await;
    // The background attempt waits for its held digest write: a cut one
    // would finish registering now.
    assert!(
        !settled(&board, Duration::from_secs(2)).await,
        "the background attempt cut its digest write"
    );
    digest_gate.open();
    assert!(settled(&board, SOON).await, "never registered");
    // The background attempt reads the address the cut start saved, and
    // registers no second one.
    assert_eq!(fixture.count("/register"), 1);
    state::drain(&digest).await;
    assert!(digest.exists() && digest.with_extension("agent").exists());
    board.close().await;
}

// F4: a binding write not finished in its bound is reported once, by one
// line that says when it is written again, not also as a failed write.
#[tokio::test]
async fn a_binding_write_held_up_is_reported_once() {
    let name = "a_binding_write_held_up_is_reported_once";
    if let Some(stderr) = child_stderr(name) {
        let lines = stderr
            .lines()
            .filter(|line| line.contains("route binding") || line.contains("t3-routes"))
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{stderr}");
        // The cause: held up behind the job that outlasted its bound, not a
        // failed write ("could not save") nor one that ran over itself.
        assert!(
            lines[0].contains("is held up by a file job there that has run over 60 s (this session's T3 Code route binding); the board keeps ringing this session through its own listeners, and the binding is written again on the next re-attach or offer."),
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
    let adapter = enter_within(config, Duration::from_secs(3), LONG)
        .await
        .unwrap();
    let binding = super::host::binding_path(&root, BANK, agent).unwrap();
    let stuck = stuck_queue(&binding).await;
    fixture.heartbeat.lock().unwrap().push_back((
        200,
        json!({"generation":1,"pending_count":0,"pending_preview":[],"ring_offer":{"generation":1}}),
    ));
    tokio::time::timeout(SOON, adapter.heartbeat())
        .await
        .expect("the confirm step waited for the stuck binding queue")
        .unwrap();
    drop(stuck);
    state::drain(&binding).await;
    adapter.close().await;
}

// Finding 5: a binding write whose wait gave up still counts as queued, so
// an older generation asked for meanwhile is not written after it; a write
// that then fails gives its claim back, so a generation newer than the one
// on disk is written again.
#[tokio::test]
async fn a_binding_generation_whose_wait_gave_up_is_not_replaced_by_an_older_one() {
    use super::adapter::{Bind, Bound, Generations, Late};
    let home = Home::new();
    let path = home.0.join("binding");
    let generations = Arc::new(Generations::default());
    // A start's total already used up: the wait gives up at once, and the
    // job stays queued, held until released.
    let cut = Bound::with_total(LONG, Duration::ZERO);
    let long = Bound::step(Some(LONG));
    let write = |generation: &'static str, gate: Option<std::sync::mpsc::Receiver<()>>| {
        let target = path.clone();
        move || {
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
            std::fs::write(&target, generation)
                .map(|()| true)
                .map_err(|_| "state_unavailable")
        }
    };
    let (release, gate) = std::sync::mpsc::channel();
    assert_eq!(
        generations
            .write(&path, 2, true, &cut, write("2", Some(gate)))
            .await,
        Bind::Late(Late::Spent(Duration::ZERO))
    );
    assert_eq!(
        generations
            .write(&path, 1, true, &long, write("1", None))
            .await,
        Bind::Older
    );
    drop(release);
    state::drain(&path).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "2");
    // Generation 4's job fails after its wait gave up: the binding on disk
    // is still generation 2, so generation 3, newer than that, is written.
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let failing = move || {
        let _ = gate.recv();
        Err("state_unavailable")
    };
    assert_eq!(
        generations.write(&path, 4, true, &cut, failing).await,
        Bind::Late(Late::Spent(Duration::ZERO))
    );
    drop(release);
    state::drain(&path).await;
    assert_eq!(
        generations
            .write(&path, 3, true, &long, write("3", None))
            .await,
        Bind::Done(true)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "3");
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

// F10 (3): a stuck queue does not shorten another queue's bound: the state
// disk is healthy (each save held only a moment) while the digest's queue
// is stuck.
#[tokio::test]
async fn a_stuck_digest_queue_leaves_the_state_save_its_bound() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let board = codex_board(&fixture, &home, |_| {}).await;
    let digest = board.config(Some(BANK), None).digest.unwrap();
    let _stuck = stuck_queue(&digest).await;
    let _state = state::slow_disk::slow(&home.0.join("agents"), Duration::from_millis(300));
    let adapter = tokio::time::timeout(SOON, enter_thread(&board))
        .await
        .expect("the entry waited for the stuck digest queue")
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
    let behind = tokio::time::timeout(
        Duration::from_secs(10),
        wait_local(&Bound::step(Some(LONG)), &queue, behind),
    )
    .await
    .expect("the step behind the hung job was waited for");
    assert_eq!(behind.err(), Some(Late::Behind(LONG)));
    drop(release);
    state::drain(&queue).await;
    assert_eq!(*order.lock().unwrap(), ["held", "behind"]);
}

// Item 8 (#2362): what close leaves when its wait on the digest's queue gives
// up, and the `<key>.sub-*` markers it removes apart from that queue.

/// Synthetic T3 placeholders for a session that writes the `<key>.t3` marker.
const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const AGENT: &str = "0123456789abcdef0123456789abcdef";
const ATTACHMENT: &str = "fedcba9876543210fedcba9876543210";
const OTHER: &str = "11111111111111111111111111111111";
/// Where a child process test finds its parent's home folder.
const CHILD_HOME: &str = "PSEUDOLIFE_BOARD_TEST_CHILD_HOME";

/// A T3 provider shim's config, which writes the `<key>.t3` marker and
/// `<key>.agent` before it attaches; its register answer names [`AGENT`].
fn t3_config(fixture: &Fixture, home: &Home) -> super::adapter::Config {
    fixture.answer(
        "register",
        Answer::json(
            200,
            json!({"agent_id":AGENT,"credential":"fixture-agent-key"}),
        ),
    );
    let mut config = adapter_config(fixture, home);
    config.codex = false;
    config.ring = true;
    config.host = super::host::Detected::Route {
        thread_id: THREAD.into(),
        env: ENV.into(),
    };
    config.bindings = Some(home.0.join("routes"));
    config.attachment = Some(ATTACHMENT.into());
    config.stand_down = true;
    config
}

/// Wait until `path` has had more than `count` jobs queued.
async fn queued_past(path: &std::path::Path, count: usize) {
    tokio::time::timeout(SOON, async {
        while state::slow_disk::queued(path) <= count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("nothing more was queued on {}", path.display()));
}

/// The names in `folder` that start with `prefix`, sorted.
fn names_with(folder: &std::path::Path, prefix: &str) -> Vec<String> {
    let mut names = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(prefix))
        .collect::<Vec<_>>();
    names.sort();
    names
}

// Item 8 (i): the subagent markers are removed on a blocking task of their
// own, started before close's bounded wait, so a digest queue held by a
// write that outlasted its bound does not keep them; only `<key>.sub-*`
// goes, and the rest of the removal stays queued behind that write.
#[tokio::test]
async fn close_removes_the_subagent_markers_past_a_stuck_digest_queue() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = enter_within(adapter_config(&fixture, &home), LONG, LONG)
        .await
        .unwrap();
    let digest = home.0.join("digest.txt");
    state::drain(&digest).await;
    assert!(digest.exists());
    for name in [
        "digest.sub-one",
        "digest.sub-two",
        "other.sub-one",
        "digest.subagent",
    ] {
        std::fs::write(home.0.join(name), "child\n").unwrap();
    }
    let stuck = stuck_queue(&digest).await;
    tokio::time::timeout(SOON, adapter.close())
        .await
        .expect("close waited for the stuck digest queue");
    assert_eq!(
        names_with(&home.0, "digest.sub-"),
        Vec::<String>::new(),
        "a stuck digest queue kept the subagent markers past close"
    );
    assert!(home.0.join("other.sub-one").exists());
    assert!(home.0.join("digest.subagent").exists());
    assert!(
        digest.exists(),
        "the digest's removal overtook the write that holds its queue"
    );
    drop(stuck);
    state::drain(&digest).await;
    assert!(!digest.exists());
}

// Item 8, condition 4 (a): after close gave up on a write that outlasted its
// bound, in a process that keeps running, the removal it left queued runs
// once that write ends, and before anything queued after it.
#[tokio::test]
async fn a_cleanup_left_at_close_runs_when_the_slow_write_ends_and_before_later_jobs() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = enter_within(adapter_config(&fixture, &home), LONG, LONG)
        .await
        .unwrap();
    let digest = home.0.join("digest.txt");
    state::drain(&digest).await;
    std::fs::write(digest.with_extension("turn"), "1\n").unwrap();
    let stuck = stuck_queue(&digest).await;
    tokio::time::timeout(SOON, adapter.close())
        .await
        .expect("close waited for the stuck digest queue");
    let left = ["txt", "turn", "agent"].map(|extension| digest.with_extension(extension));
    assert!(left.iter().all(|file| file.exists()));
    let later = {
        let left = left.clone();
        state::offload(&digest, move || {
            Ok(left
                .iter()
                .filter(|file| file.exists())
                .cloned()
                .collect::<Vec<_>>())
        })
    };
    drop(stuck);
    let seen = tokio::time::timeout(SOON, later)
        .await
        .expect("the job queued after the cleanup did not run")
        .unwrap();
    assert_eq!(
        seen,
        Vec::<std::path::PathBuf>::new(),
        "a job queued after the cleanup ran before it"
    );
}

// Item 8, condition 4 (b): a new registration of the same digest in the same
// process (so the same attachment id), whose marker and `.agent` write is
// queued behind the removal close left, keeps its files. The removal is
// held by its subagent markers' step, so the successor's write really is
// queued behind it before it runs; the successor's attach is held, so no
// later write of its own can hide a removal that ran after its files.
#[tokio::test]
async fn a_successor_queued_behind_a_left_cleanup_keeps_its_files() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let first = enter_within(t3_config(&fixture, &home), LONG, LONG)
        .await
        .unwrap();
    let digest = home.0.join("digest.txt");
    state::drain(&digest).await;
    let (marker, agent) = (digest.with_extension("t3"), digest.with_extension("agent"));
    assert!(marker.exists() && agent.exists());
    let stuck = stuck_queue(&digest).await;
    let markers = state::slow_disk::hold_markers(&digest);
    let before = state::slow_disk::queued(&digest);
    let closing = tokio::spawn(async move { first.close().await });
    queued_past(&digest, before).await;
    // The write ends; the removal heads the queue, held by the markers' step.
    drop(stuck);
    let behind = state::slow_disk::queued(&digest);
    let (attach, mut attaching) = Answer::json(
        200,
        json!({"generation":1,"pending_count":1,"pending_preview":[]}),
    )
    .gated();
    fixture.answer("attach", attach);
    let second = tokio::spawn(enter_within(t3_config(&fixture, &home), LONG, LONG));
    queued_past(&digest, behind).await;
    assert!(
        marker.exists() && agent.exists(),
        "the removal ran before the successor's write was queued behind it"
    );
    markers.open();
    // The successor sends its attach only once its marker and `.agent` are
    // written; whatever its queue holds then runs before this drain ends.
    tokio::time::timeout(SOON, attaching.wait())
        .await
        .expect("the successor did not attach");
    tokio::time::timeout(SOON, state::drain(&digest))
        .await
        .expect("the digest's queue did not drain");
    assert_eq!(
        std::fs::read_to_string(&agent).ok().as_deref(),
        Some(format!("{AGENT}\n").as_str()),
        "the successor's .agent was removed after it was written"
    );
    assert!(
        std::fs::read_to_string(&marker)
            .is_ok_and(|text| text.starts_with(&format!("{ATTACHMENT}\n"))),
        "the successor's marker was removed after it was written"
    );
    attaching.release();
    let second = tokio::time::timeout(SOON, second)
        .await
        .expect("the successor's entry did not finish")
        .unwrap()
        .unwrap();
    tokio::time::timeout(SOON, closing)
        .await
        .expect("close did not return")
        .unwrap();
    state::drain(&digest).await;
    assert_eq!(
        std::fs::read_to_string(&agent).ok().as_deref(),
        Some(format!("{AGENT}\n").as_str()),
        "the successor's .agent was removed"
    );
    assert!(
        std::fs::read_to_string(&marker)
            .is_ok_and(|text| text.starts_with(&format!("{ATTACHMENT}\n"))),
        "the successor's marker was removed"
    );
    second.close().await;
}

// Item 8, condition 4 (c): a process that exits right after close gave up.
// Close returns within its bound; the process does not exit before the
// running write has ended (the runtime joins it), and the removal queued
// behind it is dropped with the runtime, so exactly the files the close line
// names are left, and the subagent markers are gone.
#[test]
fn a_process_exiting_after_a_close_give_up_leaves_exactly_the_named_files() {
    const CLOSED: &str = "test: close returned";
    let name = "a_process_exiting_after_a_close_give_up_leaves_exactly_the_named_files";
    if std::env::var(CHILD).ok().as_deref() == Some(name) {
        let home = Home(std::env::var_os(CHILD_HOME).unwrap().into());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let fixture = Fixture::new(0);
            let adapter = enter_within(t3_config(&fixture, &home), LONG, LONG)
                .await
                .unwrap();
            let digest = home.0.join("digest.txt");
            state::drain(&digest).await;
            for extension in ["seen", "ring", "turn"] {
                std::fs::write(digest.with_extension(extension), "1\n").unwrap();
            }
            std::fs::write(home.0.join("digest.sub-child"), "child\n").unwrap();
            let (release, landed) = (home.0.join("release"), home.0.join("landed"));
            let (running, started) = tokio::sync::oneshot::channel();
            drop(state::offload(&digest, move || {
                let _ = running.send(());
                while !release.exists() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::fs::write(&landed, "landed\n").map_err(|_| "write")
            }));
            started.await.unwrap();
            state::overran(&digest);
            tokio::time::timeout(SOON, adapter.close())
                .await
                .expect("close waited for the stuck digest queue");
            eprintln!("{CLOSED}");
        });
        // The parent's folder: it removes it.
        std::mem::forget(home);
        drop(runtime);
        return;
    }
    use std::io::BufRead;
    let home = Home::new();
    let mut child = Child(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("board::enter_budget_tests::{name}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, name)
            .env(CHILD_HOME, &home.0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let (lines, read) = std::sync::mpsc::channel();
    for stream in [
        Box::new(child.0.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
        Box::new(child.0.stderr.take().unwrap()),
    ] {
        let lines = lines.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stream).lines() {
                let _ = lines.send(line.unwrap_or_default());
            }
        });
    }
    drop(lines);
    let mut output = Vec::new();
    while output.last().is_none_or(|line: &String| line != CLOSED) {
        let line = read
            .recv_timeout(SOON)
            .unwrap_or_else(|_| panic!("close did not return in time: {output:#?}"));
        output.push(line);
    }
    // The write close gave up on still runs, so the process is still here.
    assert!(child.0.try_wait().unwrap().is_none(), "{output:#?}");
    let given_up = output
        .iter()
        .filter(|line| line.contains("while this session closed, a board file job in"))
        .collect::<Vec<_>>();
    assert_eq!(given_up.len(), 1, "{output:#?}");
    assert!(
        given_up[0].contains("had already run over 60 s, so close did not wait for it; the removal of this session's files there (digest.txt, digest.seen, digest.ring, digest.turn, and digest.agent, digest.t3 while they name this session) is queued behind it and runs once it ends, unless this process exits first, which leaves them as a killed shim would: the session's next start numbers its digest above them and rewrites digest.txt, digest.agent, digest.t3; the removal of its subagent markers finished."),
        "{}",
        given_up[0]
    );
    std::fs::write(home.0.join("release"), "").unwrap();
    // Its output ends when it exits.
    loop {
        match read.recv_timeout(SOON) {
            Ok(line) => output.push(line),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => panic!("the process did not exit: {output:#?}"),
        }
    }
    let status = child.0.wait().unwrap();
    assert!(status.success(), "{output:#?}");
    assert!(
        output.iter().any(|line| line.contains("1 passed")),
        "{output:#?}"
    );
    assert!(
        home.0.join("landed").exists(),
        "the process exited before the running write ended"
    );
    assert_eq!(
        names_with(&home.0, "digest."),
        [
            "digest.agent",
            "digest.ring",
            "digest.seen",
            "digest.t3",
            "digest.turn",
            "digest.txt"
        ],
        "the files left are not those the line names"
    );
}

// Item 8, condition 1: a session's next start over the files a give-up (or
// a killed shim) left numbers its digest above the leftover digest and
// `.seen`, rewrites the digest, `.agent` and the marker, and hints.
#[tokio::test]
async fn a_start_over_its_own_leftover_files_numbers_above_and_rewrites_them() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let digest = home.0.join("digest.txt");
    // As the shim and the hooks leave them: private files.
    for (file, text) in [
        (digest.clone(), "7\nan earlier digest\n".to_owned()),
        (digest.with_extension("seen"), "9\n".to_owned()),
        (digest.with_extension("agent"), format!("{OTHER}\n")),
        (
            digest.with_extension("t3"),
            format!("{OTHER}\n1\nadmitted\n"),
        ),
    ] {
        state::atomic_write(&file, text.as_bytes(), None).unwrap();
    }
    let adapter = enter_within(t3_config(&fixture, &home), LONG, LONG)
        .await
        .unwrap();
    state::drain(&digest).await;
    assert_eq!(
        first_line(&digest),
        "10",
        "the digest was not numbered above the leftover digest and .seen"
    );
    assert_eq!(
        std::fs::read_to_string(digest.with_extension("agent")).unwrap(),
        format!("{AGENT}\n")
    );
    assert!(
        std::fs::read_to_string(digest.with_extension("t3"))
            .unwrap()
            .starts_with(&format!("{ATTACHMENT}\n"))
    );
    assert!(
        adapter.deliver_hint().await.is_some(),
        "the start over leftover files delivered no hint"
    );
    state::drain(&digest).await;
    assert_eq!(
        std::fs::read_to_string(digest.with_extension("seen"))
            .unwrap()
            .trim(),
        "10"
    );
    adapter.close().await;
}

/// The string and char literals of Rust `source` (comments skipped; raw,
/// byte and C strings included) that could name a subagent marker: any
/// holding `sub-` or ending in `.sub`, and one ending in `sub` whose next
/// literal starts with `-` (as `concat!("sub", "-x")`), each with the `fn`
/// declared last before it.
fn marker_literals(source: &str) -> Vec<(String, String)> {
    let (code, literals) = lex(source);
    let mut found = Vec::new();
    for (index, (at, text)) in literals.iter().enumerate() {
        let split = text.ends_with("sub")
            && literals
                .get(index + 1)
                .is_some_and(|(_, next)| next.starts_with('-'));
        if text.contains("sub-") || text.ends_with(".sub") || split {
            found.push((enclosing_fn(&code[..*at]), text.clone()));
        }
    }
    found
}

/// `source` with comments and literal contents blanked, and each string
/// literal's contents with its offset in that text.
fn lex(source: &str) -> (String, Vec<(usize, String)>) {
    let chars = source.chars().collect::<Vec<_>>();
    let at = |index: usize| chars.get(index).copied();
    let ident = |index: Option<usize>| {
        index
            .and_then(|index| chars.get(index))
            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    };
    let (mut code, mut literals, mut i) = (String::new(), Vec::new(), 0);
    while i < chars.len() {
        let (c, next) = (chars[i], at(i + 1));
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && at(i + 1) == Some('*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && at(i + 1) == Some('/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            code.push(' ');
            continue;
        }
        // A raw string `r#*"`, also after `b` or `c`; not a raw identifier.
        let prefixed = i >= 1 && matches!(chars[i - 1], 'b' | 'c') && !ident(i.checked_sub(2));
        if c == 'r' && (!ident(i.checked_sub(1)) || prefixed) {
            let mut quote = i + 1;
            while at(quote) == Some('#') {
                quote += 1;
            }
            if at(quote) == Some('"') {
                let hashes = quote - i - 1;
                let mut end = quote + 1;
                while end < chars.len()
                    && !(chars[end] == '"' && (1..=hashes).all(|h| at(end + h) == Some('#')))
                {
                    end += 1;
                }
                literals.push((
                    code.len(),
                    chars[quote + 1..end.min(chars.len())].iter().collect(),
                ));
                code.push_str("\"\"");
                i = end + 1 + hashes;
                continue;
            }
        }
        if c == '"' {
            let (mut end, mut text) = (i + 1, String::new());
            while end < chars.len() && chars[end] != '"' {
                if chars[end] == '\\' {
                    text.push('\\');
                    end += 1;
                }
                if let Some(c) = at(end) {
                    text.push(c);
                }
                end += 1;
            }
            literals.push((code.len(), text));
            code.push_str("\"\"");
            i = end + 1;
            continue;
        }
        if c == '\'' {
            // A char literal; otherwise a lifetime or label, left as code.
            let end = if next == Some('\\') {
                (i + 3..chars.len()).find(|&end| chars[end] == '\'')
            } else {
                (at(i + 2) == Some('\'')).then_some(i + 2)
            };
            if let Some(end) = end {
                literals.push((code.len(), chars[i + 1..end].iter().collect()));
                code.push_str("' '");
                i = end + 1;
                continue;
            }
        }
        code.push(c);
        i += 1;
    }
    (code, literals)
}

/// The name of the last `fn` declared in `code`.
fn enclosing_fn(code: &str) -> String {
    code.rmatch_indices("fn ")
        .find(|(at, _)| {
            !code[..*at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
        .map(|(at, _)| {
            code[at + 3..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect()
        })
        .unwrap_or_default()
}

// Item 8 (i), condition 2: no queue order is needed for the subagent
// markers' removal only while the shim never writes one; only the plugin's
// `subagent-board.sh` does. Every string literal in the shim's source that
// could build a marker's name is one of the two that only read or remove
// them, and the prefix helper is called only by the hint check and the
// removal. This file, whose fixtures write markers, is the one exception.
#[test]
fn the_shim_never_writes_a_subagent_marker() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let (mut found, mut prefix_calls, mut pending) = (Vec::new(), Vec::new(), vec![root.clone()]);
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let file = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if !file.ends_with(".rs") || file == "board/enter_budget_tests.rs" {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for (function, text) in marker_literals(&source) {
                found.push((file.clone(), function, text));
            }
            let (code, _) = lex(&source);
            for (at, _) in code.match_indices("subagent_prefix(") {
                if !code[..at].trim_end().ends_with("fn") {
                    prefix_calls.push((file.clone(), enclosing_fn(&code[..at])));
                }
            }
        }
    }
    found.sort();
    prefix_calls.sort();
    let owned = |items: &[(&str, &str, &str)]| {
        items
            .iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        found,
        owned(&[
            ("board/adapter.rs", "subagent_prefix", "{}.sub-"),
            ("board/adapter.rs", "sweep_stale", ".sub-"),
        ]),
        "a new literal could name a subagent marker. If it only reads or removes markers, add it to the expected list in this test; if the shim now writes one, close's removal of them needs the digest's queue order again"
    );
    assert_eq!(
        prefix_calls,
        [
            ("board/adapter.rs".to_owned(), "deliver_hint".to_owned()),
            (
                "board/adapter.rs".to_owned(),
                "remove_subagent_markers".to_owned()
            ),
        ],
        "a new caller builds a subagent marker's name. If it only reads or removes markers, add it to the expected list in this test; if the shim now writes one, close's removal of them needs the digest's queue order again"
    );
}

// The scan above reads literals, not comments or near-miss names, and keeps
// its place past char literals, lifetimes, raw strings and escapes.
#[test]
fn the_marker_scan_reads_literals_past_near_misses() {
    let texts = |source: &str| {
        marker_literals(source)
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
    };
    assert!(texts("// writes x.sub-1\n/* a /* \".sub-\" */ b */ fn f() {}").is_empty());
    assert!(texts(r#"fn f() { run("subcommand"); let s = "subagent"; }"#).is_empty());
    assert_eq!(texts(r#"fn f() { let q = '"'; w(".sub-1"); }"#), [".sub-1"]);
    assert_eq!(
        texts(r#"fn f() { let q = '\''; w("a.sub-"); }"#),
        ["a.sub-"]
    );
    assert_eq!(
        texts(r#"fn f<'a>(x: &'a str) { w(x, "k.sub-1"); }"#),
        ["k.sub-1"]
    );
    assert_eq!(
        texts(r##"fn f() { w(r#"a "q" b.sub-c"#); }"##),
        [r#"a "q" b.sub-c"#]
    );
    assert_eq!(texts(r#"fn f() { w("\".sub-"); }"#), [r#"\".sub-"#]);
    assert_eq!(
        texts(r#"fn f() { let r#type = 1; w(br"x.sub-"); }"#),
        ["x.sub-"]
    );
    assert_eq!(
        texts(r#"fn f() { w(format!("{}.sub-{}", a, b)); }"#),
        ["{}.sub-{}"]
    );
    assert_eq!(texts(r#"fn f() { w(concat!(".sub", "-x")); }"#), [".sub"]);
    assert_eq!(texts(r#"fn f() { w(concat!("sub", "-x")); }"#), ["sub"]);
    assert_eq!(texts(r#"fn f() { w(concat!("sub", '-', "x")); }"#), ["sub"]);
    assert!(texts(r#"fn f() { w("shared/sub", "file"); }"#).is_empty());
    assert_eq!(
        marker_literals(r#"fn reader() { let s = "fn x"; } fn writer() { w(".sub-") }"#),
        [("writer".to_owned(), ".sub-".to_owned())]
    );
}

// Item 8, conditions 3 and 4: close that waits out its own bound (a write
// slower than the step at exit, not one already marked) waits for its
// removal and the subagent markers' together, so it returns after one step,
// not two; its line says the write was still running and that the markers
// are still being removed, and they go once their step ends.
//
// A real wait: the step must run out. Close returns at STEP (20 s) and two
// steps one after the other take 40 s, so the 30 s limit leaves 10 s each
// way. The entry's own writes get STEP too, far above a healthy write: the
// slowest `sync_all` measured on the Windows dev VM on 2026-10-19 took 3.1 s
// (`Timing` in board.rs).
#[tokio::test]
async fn close_waiting_out_its_bound_says_the_markers_are_still_being_removed() {
    /// Close's bound here.
    const STEP: Duration = Duration::from_secs(20);
    /// Past one step, short of two.
    const LIMIT: Duration = Duration::from_secs(30);
    let name = "close_waiting_out_its_bound_says_the_markers_are_still_being_removed";
    if let Some(stderr) = child_stderr(name) {
        assert_eq!(
            lines_with(&stderr, "while this session closed, a board file job in"),
            1,
            "{stderr}"
        );
        assert!(
            stderr.contains("was still running after the 20 s close waits; the removal of this session's files there (digest.txt, digest.seen, digest.ring, digest.turn, digest.agent) is queued behind it and runs once it ends"),
            "{stderr}"
        );
        assert!(
            stderr.contains("; the removal of its subagent markers is still running, and this process waits for it before it exits. Fix: check that disk."),
            "{stderr}"
        );
        return;
    }
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = enter_within(adapter_config(&fixture, &home), LONG, STEP)
        .await
        .unwrap();
    let digest = home.0.join("digest.txt");
    state::drain(&digest).await;
    std::fs::write(home.0.join("digest.sub-child"), "child\n").unwrap();
    let (job, running, release) = gated_job(&digest, || ());
    drop(job);
    running.await.unwrap();
    let markers = state::slow_disk::hold_markers(&digest);
    tokio::time::timeout(LIMIT, adapter.close())
        .await
        .expect("close waited its bound twice");
    assert!(home.0.join("digest.sub-child").exists());
    markers.open();
    tokio::time::timeout(SOON, async {
        while home.0.join("digest.sub-child").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the subagent markers were not removed once their step ended");
    drop(release);
    state::drain(&digest).await;
    assert!(!digest.exists());
}

// Review round 3, item 3: a failed write gives its claim on `queued` back
// while a second write of the same generation is still queued, so an older
// generation passes the queue-time check and queues behind that second
// write. Checked again when it runs, it no longer overwrites the newer
// binding that landed ahead of it.
#[tokio::test]
async fn an_older_binding_queued_behind_a_failed_newer_one_does_not_overwrite_it() {
    use super::adapter::{Bind, Bound, Generations, Late};
    let home = Home::new();
    let path = home.0.join("binding");
    let generations = Arc::new(Generations::default());
    // A start's total already used up: each write is queued and not waited.
    let queue_only = Bound::with_total(LONG, Duration::ZERO);
    let write = |generation: &'static str| {
        let target = path.clone();
        move || {
            std::fs::write(&target, generation)
                .map(|()| true)
                .map_err(|_| "state_unavailable")
        }
    };
    let queued = Bind::Late(Late::Spent(Duration::ZERO));
    // Generation 4 queued and landed.
    assert_eq!(
        generations
            .write(&path, 4, true, &Bound::step(Some(LONG)), write("4"))
            .await,
        Bind::Done(true)
    );
    // Hold the queue; queue generation 6 twice, a held job between them.
    let (held, running, release) = gated_job(&path, || ());
    drop(held);
    running.await.unwrap();
    assert_eq!(
        generations
            .write(&path, 6, true, &queue_only, || Err("state_unavailable"))
            .await,
        queued
    );
    let (between, between_running, release_between) = gated_job(&path, || ());
    drop(between);
    assert_eq!(
        generations
            .write(&path, 6, true, &queue_only, write("6"))
            .await,
        queued
    );
    // The first 6 fails and gives `queued` back to 4 while the second 6 is
    // still queued; then generation 5 is asked for, and queued behind it.
    drop(release);
    between_running.await.unwrap();
    let late = generations
        .write(&path, 5, true, &queue_only, write("5"))
        .await;
    drop(release_between);
    state::drain(&path).await;
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "6",
        "generation 5 overwrote generation 6, which landed ahead of it ({late:?})"
    );
}

// Review round 3, item 2: close starts the subagent markers' removal before
// anything it waits on, here a detach request the daemon does not answer.
//
// A real bound: each request gives up after 5 s (`request` in adapter.rs),
// so a removal started only after the detach would start 5 s after that
// request was sent. The check below allows 3 s from the request's arrival
// for a removal started before it to be seen, which takes a thread start.
#[tokio::test]
async fn close_removes_the_subagent_markers_before_it_waits_for_the_detach() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = enter_within(adapter_config(&fixture, &home), LONG, LONG)
        .await
        .unwrap();
    let digest = home.0.join("digest.txt");
    std::fs::write(home.0.join("digest.sub-child"), "child\n").unwrap();
    let markers = state::slow_disk::hold_markers(&digest);
    let (detach, mut detaching) = Answer::json(200, json!({})).gated();
    fixture.answer("detach", detach);
    let closing = tokio::spawn(async move { adapter.close().await });
    tokio::time::timeout(SOON, detaching.wait())
        .await
        .expect("close sent no detach request");
    tokio::time::timeout(Duration::from_secs(3), async {
        while state::slow_disk::markers_reached(&digest) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the subagent markers' removal waited for the detach request");
    markers.open();
    tokio::time::timeout(SOON, async {
        while home.0.join("digest.sub-child").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the subagent markers were not removed");
    detaching.release();
    tokio::time::timeout(SOON, closing)
        .await
        .expect("close did not return")
        .unwrap();
}

// Review round 3, item 1: when the removal of the files beside the digest
// is itself the job that outlasts close's bound (only its subagent markers'
// step is held, nothing queued ahead of it), close says the exit waits for
// it, and the process does: it ends only once the removal has run, and no
// file beside the digest is left.
//
// A real wait: the step must run out. Close returns at STEP (20 s), and
// LIMIT leaves 10 s beyond it; the entry's own writes get STEP too, far
// above a healthy write (the slowest `sync_all` measured on the Windows dev
// VM on 2026-10-19 took 3.1 s, `Timing` in board.rs).
#[test]
fn close_whose_own_removal_runs_over_says_the_exit_waits_for_it() {
    const CLOSED: &str = "test: close returned";
    const STEP: Duration = Duration::from_secs(20);
    const LIMIT: Duration = Duration::from_secs(30);
    let name = "close_whose_own_removal_runs_over_says_the_exit_waits_for_it";
    if std::env::var(CHILD).ok().as_deref() == Some(name) {
        let home = Home(std::env::var_os(CHILD_HOME).unwrap().into());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let fixture = Fixture::new(0);
            let adapter = enter_within(t3_config(&fixture, &home), LONG, STEP)
                .await
                .unwrap();
            let digest = home.0.join("digest.txt");
            state::drain(&digest).await;
            for extension in ["seen", "ring", "turn"] {
                std::fs::write(digest.with_extension(extension), "1\n").unwrap();
            }
            std::fs::write(home.0.join("digest.sub-child"), "child\n").unwrap();
            // The parent ends the hold by writing `release`.
            let markers = state::slow_disk::hold_markers(&digest);
            let release = home.0.join("release");
            std::thread::spawn(move || {
                while !release.exists() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                markers.open();
            });
            tokio::time::timeout(LIMIT, adapter.close())
                .await
                .expect("close waited past its bound");
            eprintln!("{CLOSED}");
        });
        // The parent's folder: it removes it.
        std::mem::forget(home);
        drop(runtime);
        return;
    }
    use std::io::BufRead;
    let home = Home::new();
    let mut child = Child(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("board::enter_budget_tests::{name}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, name)
            .env(CHILD_HOME, &home.0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let (lines, read) = std::sync::mpsc::channel();
    for stream in [
        Box::new(child.0.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
        Box::new(child.0.stderr.take().unwrap()),
    ] {
        let lines = lines.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stream).lines() {
                let _ = lines.send(line.unwrap_or_default());
            }
        });
    }
    drop(lines);
    let mut output = Vec::new();
    while output.last().is_none_or(|line: &String| line != CLOSED) {
        let line = read
            .recv_timeout(LIMIT + SOON)
            .unwrap_or_else(|_| panic!("close did not return in time: {output:#?}"));
        output.push(line);
    }
    // The removal is held, so the process is still here, joining it.
    assert!(child.0.try_wait().unwrap().is_none(), "{output:#?}");
    let given_up = output
        .iter()
        .filter(|line| line.contains("while this session closed, a board file job in"))
        .collect::<Vec<_>>();
    assert_eq!(given_up.len(), 1, "{output:#?}");
    assert!(
        given_up[0].ends_with("was still running after the 20 s close waits; that job is the removal of this session's files there (digest.txt, digest.seen, digest.ring, digest.turn, and digest.agent, digest.t3 while they name this session), which finishes before this process exits: the exit waits for it on that disk if it must; the removal of its subagent markers is still running, and this process waits for it before it exits. Fix: check that disk."),
        "{}",
        given_up[0]
    );
    assert!(home.0.join("digest.txt").exists());
    std::fs::write(home.0.join("release"), "").unwrap();
    loop {
        match read.recv_timeout(SOON) {
            Ok(line) => output.push(line),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => panic!("the process did not exit: {output:#?}"),
        }
    }
    let status = child.0.wait().unwrap();
    assert!(status.success(), "{output:#?}");
    assert!(
        output.iter().any(|line| line.contains("1 passed")),
        "{output:#?}"
    );
    assert_eq!(
        names_with(&home.0, "digest."),
        Vec::<String>::new(),
        "the exit left files its running removal was to remove"
    );
}
