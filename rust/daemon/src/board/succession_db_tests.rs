//! #2478: mail to a session's old board address after its T3 Code thread
//! comes back under a new address, through `dispatch` on a disposable bank.
//! Run through `python -m board.boundary --succession`. Ids are synthetic
//! placeholders.

use crate::board::Board;
use crate::config::DaemonEnv;
use crate::service::Service;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Each test takes its own thread, because the tests of one selection share
/// a bank and run in parallel.
const THREADS: [&str; 3] = [
    "mcp:00000000-0000-4000-8000-000000000101",
    "mcp:00000000-0000-4000-8000-000000000102",
    "mcp:00000000-0000-4000-8000-000000000103",
];
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";

type Headers = HashMap<String, String>;

fn params(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn claude() -> Value {
    json!({"pull": true, "channel": false, "resumable": true, "ring": true})
}

fn codex() -> Value {
    json!({"pull": true, "channel": false, "codex": false, "resumable": true, "ring": true})
}

fn route(thread: usize) -> Value {
    json!({"kind": "t3", "thread_id": THREADS[thread], "env": ENV})
}

struct Fixture {
    service: Arc<Service>,
    board: Board,
}

impl Fixture {
    fn new() -> Self {
        let dsn = super::fixture_dsn::board_dsn();
        let path = PathBuf::from(std::env::var("PL_W2F_BOARD_CONFIG").expect("fixture config"));
        let mut config = crate::config::load(&path).unwrap();
        config.coordination.allowed_principals = vec!["alice".into(), "bob".into()];
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            path.parent().unwrap().to_path_buf(),
            dsn.clone(),
            true,
        ));
        let board = Board::new(
            service.config.coordination.clone(),
            dsn,
            service.clone(),
            Arc::new(crate::auth::PrincipalStore::new()),
        );
        Self { service, board }
    }

    async fn call(&self, action: &str, p: Value, h: &Headers, principal: &str) -> Value {
        self.board
            .dispatch(action, params(p), h, principal)
            .await
            .unwrap_or_else(|e| panic!("{action}: {e:?}"))
    }

    async fn register(&self, principal: &str, label: &str, caps: Value) -> (String, Headers) {
        let r = self
            .call(
                "register",
                json!({"label": label, "capabilities": caps}),
                &HashMap::new(),
                principal,
            )
            .await;
        let id = r["agent_id"].as_str().unwrap().to_string();
        let mut h = HashMap::new();
        h.insert("x-pl-agent".into(), id.clone());
        h.insert(
            "x-pl-agent-key".into(),
            r["credential"].as_str().unwrap().into(),
        );
        (id, h)
    }

    async fn attach(
        &self,
        h: &Headers,
        principal: &str,
        attachment: char,
        host: Option<Value>,
    ) -> Value {
        let mut p = json!({"attachment_id": attachment.to_string().repeat(32)});
        if let Some(host) = host {
            p["host"] = host;
        }
        self.call("attach", p, h, principal).await
    }

    async fn detach(&self, h: &Headers, principal: &str, attached: &Value, attachment: char) {
        self.call(
            "detach",
            json!({"attachment_id": attachment.to_string().repeat(32), "generation": attached["generation"]}),
            h,
            principal,
        )
        .await;
    }

    async fn send(&self, h: &Headers, principal: &str, to: &str, request: &str) -> Value {
        self.call(
            "send",
            json!({"to": to, "text": format!("succession proof {request}"), "request_id": request}),
            h,
            principal,
        )
        .await
    }

    async fn receive(&self, h: &Headers, principal: &str) -> Vec<Value> {
        self.call("receive", json!({}), h, principal).await["messages"]
            .as_array()
            .unwrap()
            .clone()
    }
}

fn texts(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .map(|m| m["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Slice 1's starting failure: a Claude Code row admitted on a T3 thread
/// detaches; a new row of the same principal is admitted on that thread
/// through a real attach; mail a peer sends to the old address must reach
/// the new row.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn mail_to_a_succeeded_address_reaches_the_successor() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (_peer, ph) = f.register("alice", "peer", claude()).await;
    let (a, ah) = f.register("alice", "old session", claude()).await;
    let attached = f.attach(&ah, "alice", 'a', Some(route(0))).await;
    assert_eq!(attached["host"], json!({"kind": "t3", "generation": 1}));
    f.detach(&ah, "alice", &attached, 'a').await;
    let (_b, bh) = f.register("alice", "new session", claude()).await;
    let taken = f.attach(&bh, "alice", 'b', Some(route(0))).await;
    assert_eq!(taken["host"], json!({"kind": "t3", "generation": 1}), "{taken}");

    let sent = f.send(&ph, "alice", &a, "after").await;
    eprintln!("send receipt to the succeeded address: {sent}");
    let got = f.receive(&bh, "alice").await;
    eprintln!("successor receive: {:?}", texts(&got));
    assert_eq!(
        texts(&got),
        vec!["succession proof after".to_string()],
        "the successor reads mail sent to its old address once"
    );
}

/// The working control: the old row is released and nobody takes the
/// thread; its mail waits and it reads it when it attaches again.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn an_idle_release_keeps_mail_on_the_same_address() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (_peer, ph) = f.register("alice", "peer", claude()).await;
    let (a, ah) = f.register("alice", "released session", claude()).await;
    let attached = f.attach(&ah, "alice", 'a', Some(route(1))).await;
    f.detach(&ah, "alice", &attached, 'a').await;
    f.send(&ph, "alice", &a, "waiting").await;
    let back = f.attach(&ah, "alice", 'c', Some(route(1))).await;
    assert_eq!(back["host"], json!({"kind": "t3", "generation": 1}), "{back}");
    let got = f.receive(&ah, "alice").await;
    assert_eq!(texts(&got), vec!["succession proof waiting".to_string()]);
}

/// Slice 2's starting failure, recorded as today's behaviour: a Codex row
/// on the thread holds no route (`no_marker`), so a Claude Code row
/// admitted on the same thread is no visible successor and the Codex row's
/// mail stays unread.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_codex_row_has_no_recorded_thread() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (_peer, ph) = f.register("alice", "peer", claude()).await;
    let (a, ah) = f.register("alice", "codex session", codex()).await;
    let attached = f.attach(&ah, "alice", 'a', Some(route(2))).await;
    assert_eq!(
        attached["host"],
        json!({"kind": "t3", "refused": "no_marker"})
    );
    f.detach(&ah, "alice", &attached, 'a').await;
    let (_b, bh) = f.register("alice", "claude session", claude()).await;
    let taken = f.attach(&bh, "alice", 'b', Some(route(2))).await;
    assert_eq!(taken["host"], json!({"kind": "t3", "generation": 1}), "{taken}");
    let sent = f.send(&ph, "alice", &a, "codex").await;
    eprintln!("send receipt to the codex address: {sent}");
    let got = f.receive(&bh, "alice").await;
    eprintln!("claude receive: {:?}", texts(&got));
}
