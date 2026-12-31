//! Port of Python #637 (tests/test_codex_coordination_recovery.py): an
//! existing Codex thread's authority check recovers one transient failure
//! with the same adapter, and a check that stays unresolved never forwards
//! the call and says why.
mod board_fixture;
use board_fixture::*;
use pseudolife_stdio::board::{Board, Options, Preparation};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

const OTHER: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
const TRANSPORT: &str = "Coordination: authority validation failed (transport_unavailable); saved state was preserved. Retry when the bank responds.";
const UNAVAILABLE: &str = "Coordination: authority validation failed (context_unavailable); saved state was preserved. Retry when the bank responds.";
const UNREADABLE: &str = "Coordination: authority validation failed (context_unreadable); saved state was preserved. Retry when the bank responds.";
const TIMEOUT: &str = "Coordination: authority validation timed out (timeout); saved state was preserved. Retry when the bank responds.";
const ACCESS: &str = "Coordination: authority validation was refused by authentication or access policy; saved state was preserved. Check the configured credential and access.";
const BANK_HINT: &str = "Coordination: the saved mailbox belongs to a different bank than this daemon serves; state was preserved. Point this client back at that bank, or move the saved state aside and restart the session to register on this one.";
const PRINCIPAL_HINT: &str = "Coordination: the daemon now maps this login to a different principal than the saved mailbox was registered under (same bank); state was preserved. Restart the session to register a new address (mail sent to the old address is not carried over), or restore the previous login to keep this one.";
const CREDENTIAL: &str = "Coordination: credential source changed or is unavailable; saved identity was preserved. Retry after credential setup completes.";

fn codex_runtime(
    fixture: &Fixture,
    token: Option<std::path::PathBuf>,
) -> Arc<pseudolife_stdio::lifecycle::Runtime> {
    let base = runtime(fixture, true);
    let Some(token) = token else {
        return base;
    };
    Arc::new(pseudolife_stdio::lifecycle::Runtime {
        url: base.url.clone(),
        provider: pseudolife_stdio::credentials::CredentialProvider::new(None, Some(token))
            .unwrap(),
        session: base.session.clone(),
        health: base.health.clone(),
        instructions_note: String::new(),
        cache: None,
    })
}
fn codex_options(runtime: &pseudolife_stdio::lifecycle::Runtime, home: &Home) -> Options {
    let mut options = registration_options(runtime, home, "1");
    // Wide enough for a loopback answer on a loaded Windows runner; the
    // deadline cases hold their answer well past it.
    options.timing.validation = Duration::from_secs(1);
    options
}
async fn ack(board: &Board) -> Result<Preparation, rmcp::ErrorData> {
    board
        .prepare_call(
            "memory_message",
            Some(
                json!({"action":"ack","message_id":"33333333333333333333333333333333"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            &json!({"threadId":BANK}),
        )
        .await
}
async fn attached(fixture: &Fixture, board: &Board) {
    let Ok(Preparation::Forward(call)) = ack(board).await else {
        panic!("the thread did not attach");
    };
    assert!(call.operation.headers.contains_key("x-pl-agent"));
    assert_eq!(fixture.count("/register"), 1);
}
fn contexts_since(fixture: &Fixture, start: usize) -> Vec<Value> {
    fixture.requests.lock().unwrap()[start..]
        .iter()
        .filter(|request| request.path.ends_with("/context"))
        .map(|request| request.body.clone())
        .collect()
}
fn mark(fixture: &Fixture) -> usize {
    fixture.requests.lock().unwrap().len()
}

#[tokio::test]
async fn codex_existing_thread_makes_one_read_only_check_per_call() {
    // Python reads the thread's identity headers from the adapter after its
    // one check; a second network check per call was a Rust-only extra.
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = codex_runtime(&fixture, None);
    let board = Board::attach_options(runtime.clone(), codex_options(&runtime, &home)).await;
    attached(&fixture, &board).await;
    let start = mark(&fixture);
    let Ok(Preparation::Forward(call)) = ack(&board).await else {
        panic!("an existing thread's call was refused");
    };
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    assert_eq!(
        contexts_since(&fixture, start),
        vec![json!({"read_only":true})]
    );
    board.close().await;
}

#[tokio::test]
async fn codex_existing_thread_recovers_one_transient_check() {
    let ordinary = || Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}));
    for (name, blip) in [
        ("dropped", Answer::text(0, b"")),
        ("body cut", ordinary().truncated()),
        ("503", Answer::json(503, json!({"error":"private fixture"}))),
        ("deadline", ordinary().delayed(Duration::from_millis(3500))),
        // An answer that cannot be read as a bank identity names no bank:
        // an outage, not a verdict (2026-10-23, Python `fetch_context`).
        ("malformed", Answer::json(200, json!({"private":"fixture"}))),
        ("not json", Answer::text(200, b"private fixture")),
    ] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let runtime = codex_runtime(&fixture, None);
        let board = Board::attach_options(runtime.clone(), codex_options(&runtime, &home)).await;
        attached(&fixture, &board).await;
        let attaches = fixture.count("/attach");
        let start = mark(&fixture);
        fixture.answer("context", blip);
        let Ok(Preparation::Forward(call)) = ack(&board).await else {
            panic!("{name}: one transient check refused the call");
        };
        assert_eq!(
            call.operation.headers["x-pl-agent"], "fixture-agent",
            "{name}"
        );
        assert_eq!(
            contexts_since(&fixture, start),
            vec![json!({"read_only":true}); 2],
            "{name}"
        );
        assert_eq!(fixture.count("/register"), 1, "{name}");
        assert_eq!(fixture.count("/attach"), attaches, "{name}");
        board.close().await;
    }
}

#[tokio::test]
async fn codex_unresolved_check_never_forwards_and_names_its_cause() {
    let slow = || {
        Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}))
            .delayed(Duration::from_millis(3500))
    };
    let cases: Vec<(&str, Vec<Answer>, usize, &str)> = vec![
        (
            "dropped",
            vec![Answer::text(0, b""), Answer::text(0, b"")],
            2,
            TRANSPORT,
        ),
        (
            "503",
            vec![Answer::json(503, json!({})), Answer::json(503, json!({}))],
            2,
            UNAVAILABLE,
        ),
        ("deadline", vec![slow(), slow()], 2, TIMEOUT),
        // Not in Python's transient set: a 501 is answered at once.
        ("501", vec![Answer::json(501, json!({}))], 1, UNAVAILABLE),
        ("401", vec![Answer::json(401, json!({}))], 1, ACCESS),
        ("403", vec![Answer::json(403, json!({}))], 1, ACCESS),
        (
            "malformed",
            vec![
                Answer::json(200, json!({"private":"fixture"})),
                Answer::json(200, json!({"private":"fixture"})),
            ],
            2,
            UNREADABLE,
        ),
        (
            "not json",
            vec![
                Answer::text(200, b"private fixture"),
                Answer::text(200, b"private fixture"),
            ],
            2,
            UNREADABLE,
        ),
        // The near miss: a readable answer naming another bank is a verdict.
        (
            "other bank",
            vec![Answer::json(
                200,
                json!({"bank_id":OTHER,"principal":"fixture"}),
            )],
            1,
            BANK_HINT,
        ),
        ("mismatch", vec![], 1, BANK_HINT),
        // A principal change mid-session names it and its fix.
        (
            "other principal",
            vec![Answer::json(
                200,
                json!({"bank_id":BANK,"principal":"another-login"}),
            )],
            1,
            PRINCIPAL_HINT,
        ),
    ];
    for (name, answers, checks, hint) in cases {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let runtime = codex_runtime(&fixture, None);
        let board = Board::attach_options(runtime.clone(), codex_options(&runtime, &home)).await;
        attached(&fixture, &board).await;
        let start = mark(&fixture);
        for answer in answers {
            fixture.answer("context", answer);
        }
        if name == "mismatch" {
            *fixture.bank.lock().unwrap() = OTHER.into();
        }
        let error = ack(&board).await.err().unwrap();
        let data = error.data.unwrap();
        assert_eq!(data["classification"], "coordination_unavailable", "{name}");
        assert_eq!(data["operation_outcome"], "not_dispatched", "{name}");
        assert_eq!(data["hint"], hint, "{name}");
        assert!(!data.to_string().contains("private fixture"), "{name}");
        assert_eq!(contexts_since(&fixture, start).len(), checks, "{name}");
        assert_eq!(fixture.count("/register"), 1, "{name}");
        *fixture.bank.lock().unwrap() = BANK.into();
        board.close().await;
    }
}

#[tokio::test]
async fn codex_check_spanning_a_credential_rotation_is_never_retried() {
    // A failed read may span a credential rotation: that authority is not
    // retried, even when its failure looked transient.
    for retried in [false, true] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let token = home.0.join("token");
        pseudolife_stdio::board::state::atomic_write(&token, b"fictional-bank-a\n", None).unwrap();
        let runtime = codex_runtime(&fixture, Some(token.clone()));
        let mut options = codex_options(&runtime, &home);
        options.timing.validation = Duration::from_secs(5);
        let board = Board::attach_options(runtime.clone(), options).await;
        attached(&fixture, &board).await;
        let start = mark(&fixture);
        if retried {
            fixture.answer("context", Answer::text(0, b""));
        }
        let held = if retried {
            Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}))
        } else {
            Answer::text(0, b"")
        };
        let (held, mut gate) = held.gated();
        fixture.answer("context", held);
        let pending = {
            let board = board.clone();
            tokio::spawn(async move { ack(&board).await })
        };
        gate.wait().await;
        pseudolife_stdio::board::state::atomic_write(&token, b"fictional-bank-b\n", None).unwrap();
        gate.release();
        let error = pending.await.unwrap().err().unwrap();
        let data = error.data.unwrap();
        assert_eq!(data["hint"], CREDENTIAL, "retried={retried}");
        assert_eq!(data["operation_outcome"], "not_dispatched");
        assert_eq!(
            contexts_since(&fixture, start).len(),
            1 + usize::from(retried),
            "retried={retried}"
        );
        board.close().await;
    }
}

#[tokio::test]
async fn codex_startup_failures_name_the_attachment() {
    // Startup is "identity attachment", not "authority validation".
    let slow = Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"}))
        .delayed(Duration::from_millis(3500));
    for (name, action, answer, hint) in [
        (
            "503",
            "context",
            Answer::json(503, json!({})),
            "Coordination: identity attachment failed (context_unavailable); saved state was preserved. Retry when the bank responds.",
        ),
        (
            "timeout",
            "context",
            slow,
            "Coordination: identity attachment timed out (timeout); saved state was preserved. Retry when the bank responds.",
        ),
        (
            "busy",
            "attach",
            Answer::json(400, json!({"error":"attachment_busy"})),
            "Coordination: identity attachment is busy (attachment_busy); saved state was preserved. Wait for the prior attachment lease to expire.",
        ),
        (
            "access",
            "attach",
            Answer::json(403, json!({"error":"attachment_busy"})),
            "Coordination: identity attachment was refused by authentication or access policy; saved state was preserved. Check the configured credential and access.",
        ),
    ] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let runtime = codex_runtime(&fixture, None);
        let mut options = codex_options(&runtime, &home);
        // Only the timeout case needs a short budget. The others must
        // finish attaching (context, register, private state, attach),
        // which took over 1 s on the Windows dev VM's slow disk.
        options.timing.startup = if name == "timeout" {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(10)
        };
        fixture.answer(action, answer);
        let board = Board::attach_options(runtime.clone(), options).await;
        let error = ack(&board).await.err().unwrap();
        assert_eq!(error.data.unwrap()["hint"], hint, "{name}");
        assert!(fixture.count("/attach") <= 1);
        board.close().await;
    }
}

#[tokio::test]
async fn codex_resumed_board_call_recovers_when_previous_attachment_detaches() {
    for (name, args) in [
        ("memory_agents", json!({"action":"list"})),
        (
            "memory_agents",
            json!({"action":"update","status":"resumed"}),
        ),
        ("memory_message", json!({"action":"receive","ack":true})),
    ] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let runtime = codex_runtime(&fixture, None);
        let options = codex_options(&runtime, &home);
        let previous = Board::attach_options(runtime.clone(), options.clone()).await;
        attached(&fixture, &previous).await;
        let board = Board::attach_options(runtime, options).await;
        // A busy result from an ordinary call must not make the following
        // board call skip recovery just because the negative cache is warm.
        fixture.answer(
            "attach",
            Answer::json(400, json!({"error":"attachment_busy"})),
        );
        let Ok(Preparation::Forward(ordinary)) = board
            .prepare_call("memory_search", None, &json!({"threadId":BANK}))
            .await
        else {
            panic!("initial ordinary call was refused");
        };
        assert!(!ordinary.operation.headers.contains_key("x-pl-agent"));
        let (busy, mut gate) = Answer::json(400, json!({"error":"attachment_busy"})).gated();
        fixture.answer("attach", busy);
        let resumed = {
            let board = board.clone();
            tokio::spawn(async move {
                board
                    .prepare_call(name, args.as_object().cloned(), &json!({"threadId":BANK}))
                    .await
            })
        };
        gate.wait().await;
        // Ordinary work on the same thread can reach the upstream and
        // return while this call is still inside its attachment attempt.
        tokio::time::timeout(Duration::from_secs(3), async {
            let Ok(Preparation::Forward(call)) = board
                .prepare_call("memory_search", None, &json!({"threadId":BANK}))
                .await
            else {
                panic!("ordinary memory call was refused");
            };
            assert!(!call.operation.headers.contains_key("x-pl-agent"));
            board
                .finish_call(&call, &mut rmcp::model::CallToolResult::success(vec![]))
                .await;
        })
        .await
        .expect("ordinary memory call was held behind board attachment");
        previous.close().await;
        assert_eq!(fixture.count("/detach"), 1);
        gate.release();

        let Ok(Preparation::Forward(call)) = resumed.await.unwrap() else {
            panic!("{name}: resumed call was refused after the prior attachment detached");
        };
        assert_eq!(
            call.operation
                .headers
                .get("x-pl-agent")
                .and_then(|v| v.to_str().ok()),
            Some("fixture-agent"),
            "{name}: resumed call fell back to an unbound request"
        );
        assert_eq!(fixture.count("/attach"), 4);
        assert_eq!(fixture.count("/register"), 1);
        board.close().await;
    }
}

#[tokio::test]
async fn codex_resumed_board_call_refuses_a_continuing_holder_then_recovers() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = codex_runtime(&fixture, None);
    let mut options = codex_options(&runtime, &home);
    options.timing.registry_retry = Duration::from_secs(1);
    let previous = Board::attach_options(runtime.clone(), options.clone()).await;
    attached(&fixture, &previous).await;
    // The fixture holds the competing generation for the whole wait. The
    // explicit expiry below stands in for the daemon's lease clock.
    for _ in 0..12 {
        fixture.answer(
            "attach",
            Answer::json(400, json!({"error":"attachment_busy"})),
        );
    }
    let board = Board::attach_options(runtime.clone(), options).await;
    let error = tokio::time::timeout(Duration::from_secs(15), ack(&board))
        .await
        .expect("a busy attachment outlasted the call's recovery period")
        .err()
        .expect("a board write was prepared while the prior holder still owned the lease");
    let data = error.data.unwrap();
    assert_eq!(data["operation_outcome"], "not_dispatched");
    assert!(data["hint"].as_str().unwrap().contains("attachment_busy"));
    let attempts = fixture.count("/attach");
    assert!((3..=11).contains(&attempts), "attach attempts: {attempts}");
    let Ok(Preparation::Forward(list)) = board
        .prepare_call("memory_agents", None, &json!({"threadId":BANK}))
        .await
    else {
        panic!("reduced list was refused");
    };
    assert!(!list.operation.headers.contains_key("x-pl-agent"));
    let hint = board
        .finish_call(&list, &mut rmcp::model::CallToolResult::success(vec![]))
        .await
        .unwrap();
    assert!(hint.contains("attachment_busy"));
    assert_eq!(fixture.count("/attach"), attempts);
    assert_eq!(fixture.count("/detach"), 0);
    // The remaining scripted refusals model a stale lease while its holder
    // has stopped heartbeating. It clears without a detach or a new address.
    fixture.answers.lock().unwrap().remove("attach");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let Ok(Preparation::Forward(call)) = ack(&board).await else {
        panic!("the next call did not recover after expiry");
    };
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    assert_eq!(fixture.count("/register"), 1);
    board.close().await;
    previous.close().await;
}

#[tokio::test]
async fn codex_cancelled_attach_can_be_recovered_by_the_same_shim() {
    let fixture = Fixture::new(0);
    let home = Home::new();
    let runtime = codex_runtime(&fixture, None);
    let options = codex_options(&runtime, &home);
    let previous = Board::attach_options(runtime.clone(), options.clone()).await;
    attached(&fixture, &previous).await;
    previous.close().await;
    fixture.answer(
        "attach",
        Answer::json(400, json!({"error":"attachment_busy"})),
    );
    let (accepted, mut reply) = Answer::json(200, json!({"generation":2})).gated();
    fixture.answer("attach", accepted);
    let board = Board::attach_options(runtime, options).await;
    let pending = {
        let board = board.clone();
        tokio::spawn(async move { ack(&board).await })
    };
    reply.wait().await;
    pending.abort();
    assert!(matches!(pending.await, Err(error) if error.is_cancelled()));
    reply.release();
    let Ok(Preparation::Forward(call)) = ack(&board).await else {
        panic!("the next call could not complete attachment");
    };
    assert_eq!(call.operation.headers["x-pl-agent"], "fixture-agent");
    {
        let log = fixture.requests.lock().unwrap();
        let attachments: Vec<_> = log
            .iter()
            .filter(|request| request.path.ends_with("/attach"))
            .map(|request| &request.body["attachment_id"])
            .collect();
        assert_eq!(attachments.len(), 4);
        assert_ne!(attachments[0], attachments[1]);
        assert_eq!(attachments[1], attachments[2]);
        assert_eq!(attachments[2], attachments[3]);
    }
    assert_eq!(fixture.count("/register"), 1);
    board.close().await;
}

#[tokio::test]
async fn codex_shutdown_detaches_the_retried_attachment_before_exit() {
    for (lost_reply, granted) in [(false, true), (true, true), (true, false)] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let runtime = codex_runtime(&fixture, None);
        let options = codex_options(&runtime, &home);
        let previous = Board::attach_options(runtime.clone(), options.clone()).await;
        attached(&fixture, &previous).await;
        previous.close().await;
        fixture.answer(
            "attach",
            Answer::json(400, json!({"error":"attachment_busy"})),
        );
        let accepted = || Answer::json(200, json!({"generation":3}));
        let (answer, mut reply) = if lost_reply {
            Answer::text(0, b"")
        } else {
            accepted()
        }
        .gated();
        fixture.answer("attach", answer);
        if lost_reply {
            fixture.answer(
                "attachment",
                if granted {
                    accepted()
                } else {
                    Answer::json(400, json!({"error":"stale_attachment"}))
                },
            );
        }
        let board = Board::attach_options(runtime, options).await;
        let pending = {
            let board = board.clone();
            tokio::spawn(async move { ack(&board).await })
        };
        reply.wait().await;
        let closing = {
            let board = board.clone();
            tokio::spawn(async move { board.close().await })
        };
        let data = pending
            .await
            .unwrap()
            .err()
            .expect("call forwarded during shutdown")
            .data
            .unwrap();
        assert_eq!(data["operation_outcome"], "not_dispatched");
        reply.release();
        tokio::time::timeout(Duration::from_secs(10), closing)
            .await
            .unwrap()
            .unwrap();
        let log = fixture.requests.lock().unwrap();
        let attaches: Vec<_> = log
            .iter()
            .filter(|request| request.path.ends_with("/attach"))
            .collect();
        let detaches: Vec<_> = log
            .iter()
            .filter(|request| request.path.ends_with("/detach"))
            .collect();
        assert_eq!(attaches.len(), 3);
        if lost_reply {
            let checked = log
                .iter()
                .find(|request| request.path.ends_with("/attachment"))
                .unwrap();
            assert_eq!(
                checked.body["attachment_id"],
                attaches[2].body["attachment_id"]
            );
        }
        assert_eq!(detaches.len(), 1 + usize::from(granted));
        if granted {
            assert_eq!(
                detaches[1].body["attachment_id"],
                attaches[2].body["attachment_id"]
            );
            assert_eq!(detaches[1].body["generation"], 3);
        }
    }
}

#[tokio::test]
async fn codex_attachment_recovery_fences_a_changed_credential_or_shutdown() {
    for shutdown in [false, true] {
        let fixture = Fixture::new(0);
        let home = Home::new();
        let token = home.0.join("bearer");
        pseudolife_stdio::board::state::atomic_write(&token, b"fictional-bank-a\n", None).unwrap();
        let runtime = codex_runtime(&fixture, Some(token.clone()));
        let options = codex_options(&runtime, &home);
        let previous = Board::attach_options(runtime.clone(), options.clone()).await;
        attached(&fixture, &previous).await;
        previous.close().await;
        fixture.answer(
            "attach",
            Answer::json(400, json!({"error":"attachment_busy"})),
        );
        // The resumed attempt checks the context twice before its first
        // attach. Hold the third check, before it can resend the agent key.
        for _ in 0..2 {
            fixture.answer(
                "context",
                Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"})),
            );
        }
        let (context, mut reply) =
            Answer::json(200, json!({"bank_id":BANK,"principal":"fixture"})).gated();
        fixture.answer("context", context);
        let board = Board::attach_options(runtime, options).await;
        let pending = {
            let board = board.clone();
            tokio::spawn(async move { ack(&board).await })
        };
        reply.wait().await;
        if shutdown {
            tokio::time::timeout(Duration::from_secs(3), board.close())
                .await
                .unwrap();
        } else {
            pseudolife_stdio::board::state::atomic_write(&token, b"fictional-bank-b\n", None)
                .unwrap();
        }
        reply.release();
        let error = pending
            .await
            .unwrap()
            .err()
            .expect("call forwarded with stale authority");
        let data = error.data.unwrap();
        assert_eq!(data["operation_outcome"], "not_dispatched");
        assert_eq!(
            data["hint"],
            if shutdown {
                "Coordination: session is closing."
            } else {
                CREDENTIAL
            }
        );
        assert_eq!(fixture.count("/attach"), 2);
        assert_eq!(fixture.count("/detach"), 1);
        board.close().await;
    }
}
