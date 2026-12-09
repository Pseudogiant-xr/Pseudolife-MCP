//! Attach's `host` parameter through the adapter (spec 2026-12-09 board
//! wake, phase 1): an older daemon's refusal drops only `host`, a refused
//! `host` never costs the attach, and an admitted route is bound locally.
//! Thread and environment ids are synthetic placeholders.
mod board_fixture;
use board_fixture::*;
use pseudolife_stdio::board::adapter::Adapter;
use pseudolife_stdio::board::host::{self, Detected};
use serde_json::json;

const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const AGENT: &str = "0123456789abcdef0123456789abcdef";

fn route() -> Detected {
    Detected::Route {
        thread_id: THREAD.into(),
        env: ENV.into(),
    }
}

fn attaches(fixture: &Fixture) -> Vec<serde_json::Value> {
    fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.path.ends_with("/attach"))
        .map(|request| request.body.clone())
        .collect()
}

#[tokio::test]
async fn an_older_daemon_refusing_host_keeps_ring_and_its_deadline() {
    let fixture = Fixture::new(0);
    // A daemon from before host identity refuses phase 2a's fields first,
    // then `host` (phase 2a's first skew tier, spec §4.1).
    for _ in 0..2 {
        fixture.answer(
            "attach",
            Answer::json(400, json!({"error":"unexpected_parameter"})),
        );
    }
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    config.ring = true;
    config.host = route();
    let adapter = Adapter::enter(config).await.unwrap();
    adapter.reattach().await.unwrap();
    let attach = attaches(&fixture);
    assert_eq!(
        attach[0]["host"],
        json!({"kind":"t3","thread_id":THREAD,"env":ENV})
    );
    assert_eq!(attach[0]["ring"], true);
    assert!(attach[1].get("stand_down").is_none());
    assert!(attach[1].get("host").is_some());
    // Then only `host` is dropped: the daemon took ring and its deadline before.
    assert!(attach[2].get("host").is_none());
    assert_eq!(attach[2]["ring"], true);
    assert!(attach[2].get("ring_armed_until").is_some());
    // Remembered: a re-attach never sends it again.
    assert!(attach[3].get("host").is_none());
    assert_eq!(attach[3]["ring"], true);
    assert_eq!(attach.len(), 4);
    adapter.close().await;
}

#[tokio::test]
async fn a_refused_host_is_retried_without_it() {
    let fixture = Fixture::new(0);
    fixture.answer(
        "attach",
        Answer::json(
            400,
            json!({"error":"invalid_host","param":"host","action":"attach"}),
        ),
    );
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    config.host = Detected::Refused("no_env_id");
    let adapter = Adapter::enter(config).await.unwrap();
    let attach = attaches(&fixture);
    assert_eq!(
        attach[0]["host"],
        json!({"kind":"t3","refused":"no_env_id"})
    );
    assert!(attach[1].get("host").is_none());
    assert_eq!(attach.len(), 2);
    adapter.close().await;
}

#[tokio::test]
async fn a_session_without_a_host_sends_none() {
    // Near-miss: Detected::None (a CLI from a T3 shell, any other host).
    let fixture = Fixture::new(0);
    let home = Home::new();
    let adapter = Adapter::enter(adapter_config(&fixture, &home))
        .await
        .unwrap();
    assert!(attaches(&fixture)[0].get("host").is_none());
    adapter.close().await;
}

fn bound(home: &Home) -> std::path::PathBuf {
    home.0.join("routes").join(BANK).join(AGENT)
}

async fn enter_with_reply(host_reply: serde_json::Value, detected: Detected) -> (Fixture, Home) {
    let fixture = Fixture::new(0);
    fixture.answer(
        "register",
        Answer::json(
            200,
            json!({"agent_id":AGENT,"credential":"fixture-agent-key"}),
        ),
    );
    fixture.answer(
        "attach",
        Answer::json(
            200,
            json!({"generation":1,"pending_count":0,"pending_preview":[],"host":host_reply}),
        ),
    );
    let home = Home::new();
    let mut config = adapter_config(&fixture, &home);
    config.host = detected;
    config.bindings = Some(home.0.join("routes"));
    let adapter = Adapter::enter(config).await.unwrap();
    adapter.close().await;
    (fixture, home)
}

#[tokio::test]
#[cfg_attr(windows, ignore = "atomic replace: run on the Windows dev VM")]
async fn an_admitted_route_is_bound_under_the_bank() {
    let (_fixture, home) = enter_with_reply(json!({"kind":"t3","generation":3}), route()).await;
    let bytes = std::fs::read(bound(&home)).expect("the binding");
    assert_eq!(bytes, host::binding_bytes(AGENT, THREAD, ENV, 3));
}

#[tokio::test]
async fn a_refused_or_absent_route_binds_nothing() {
    // Near-misses: the daemon refused the route; the session sent none.
    let (_f, home) =
        enter_with_reply(json!({"kind":"t3","refused":"duplicate_route"}), route()).await;
    assert!(!bound(&home).exists());
    let (_f, home) = enter_with_reply(json!({"kind":"t3","generation":1}), Detected::None).await;
    assert!(!home.0.join("routes").exists());
}
