//! #2478: mail to a session's earlier board address after its T3 Code
//! thread comes back under a new address, through `dispatch` on a
//! disposable bank. Run through `python -m board.boundary --succession`.
//! Every takeover here comes from a real attach through the daemon; SQL only
//! ages a lease, makes a row idle, marks a message as the maintainer's or
//! deletes a message row as prune would, each said where it is done. Ids are
//! synthetic placeholders.

use crate::board::Board;
use crate::board::error::BoardError;
use crate::config::DaemonEnv;
use crate::service::Service;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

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

/// Each test takes its own thread, because the tests of one selection share
/// a bank and run in parallel.
fn route(thread: u32) -> Value {
    json!({"kind": "t3", "thread_id": format!("mcp:00000000-0000-4000-8000-{thread:012}"),
           "env": ENV})
}

struct Fixture {
    service: Arc<Service>,
    board: Board,
}

struct Row {
    id: String,
    h: Headers,
    principal: &'static str,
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

    async fn try_call(
        &self,
        action: &str,
        p: Value,
        h: &Headers,
        principal: &str,
    ) -> Result<Value, BoardError> {
        self.board.dispatch(action, params(p), h, principal).await
    }

    async fn call(&self, action: &str, p: Value, h: &Headers, principal: &str) -> Value {
        self.try_call(action, p, h, principal)
            .await
            .unwrap_or_else(|e| panic!("{action}: {e:?}"))
    }

    async fn register(&self, principal: &'static str, label: &str, caps: Value) -> Row {
        self.register_in(principal, label, caps, "succession").await
    }

    async fn register_in(
        &self,
        principal: &'static str,
        label: &str,
        caps: Value,
        project: &str,
    ) -> Row {
        let r = self
            .call(
                "register",
                json!({"label": label, "capabilities": caps, "project": project}),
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
        Row { id, h, principal }
    }

    async fn attach(&self, row: &Row, attachment: char, host: Option<Value>) -> Value {
        let mut p = json!({"attachment_id": attachment.to_string().repeat(32)});
        if let Some(host) = host {
            p["host"] = host;
        }
        self.call("attach", p, &row.h, row.principal).await
    }

    async fn detach(&self, row: &Row, attached: &Value, attachment: char) {
        self.call(
            "detach",
            json!({"attachment_id": attachment.to_string().repeat(32),
                   "generation": attached["generation"]}),
            &row.h,
            row.principal,
        )
        .await;
    }

    async fn heartbeat(&self, row: &Row, attached: &Value, attachment: char) -> Value {
        self.call(
            "heartbeat",
            json!({"attachment_id": attachment.to_string().repeat(32),
                   "generation": attached["generation"]}),
            &row.h,
            row.principal,
        )
        .await
    }

    async fn try_send(&self, from: &Row, to: &str, request: &str) -> Result<Value, BoardError> {
        self.try_call(
            "send",
            json!({"to": to, "text": format!("succession proof {request}"), "request_id": request}),
            &from.h,
            from.principal,
        )
        .await
    }

    async fn send(&self, from: &Row, to: &str, request: &str) -> Value {
        self.try_send(from, to, request)
            .await
            .unwrap_or_else(|e| panic!("send {request}: {e:?}"))
    }

    async fn receive(&self, row: &Row) -> Vec<Value> {
        self.call("receive", json!({}), &row.h, row.principal).await["messages"]
            .as_array()
            .unwrap()
            .clone()
    }

    async fn sql(&self, statement: &str, values: &[&(dyn tokio_postgres::types::ToSql + Sync)]) {
        let storage = self.service.snapshot().storage.unwrap();
        storage.client().execute(statement, values).await.unwrap();
    }

    async fn count(&self, statement: &str, value: &str) -> i64 {
        let storage = self.service.snapshot().storage.unwrap();
        storage
            .client()
            .query_one(statement, &[&value])
            .await
            .unwrap()
            .get(0)
    }

    async fn host_refused(&self, agent: &str) -> Option<String> {
        let storage = self.service.snapshot().storage.unwrap();
        storage
            .client()
            .query_one(
                "SELECT host_refused FROM coordination_agents WHERE agent_id=$1",
                &[&agent],
            )
            .await
            .unwrap()
            .get(0)
    }

    /// The row's attachment lease ends now, as a session killed without a
    /// detach leaves it a minute later (simulated).
    async fn lapse(&self, agent: &str) {
        self.sql(
            "UPDATE coordination_agents SET lease_until=extract(epoch FROM now())-1 \
             WHERE agent_id=$1",
            &[&agent],
        )
        .await;
    }

    /// Long idle, so a send is decided on the park, not as `hinted`.
    async fn idle(&self, agent: &str) {
        self.sql(
            "UPDATE coordination_agents SET last_activity=last_activity-100000 WHERE agent_id=$1",
            &[&agent],
        )
        .await;
    }

    async fn listed(&self, viewer: &Row, agent: &str) -> Value {
        let listed = self
            .call("agents", json!({}), &viewer.h, viewer.principal)
            .await;
        listed["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agent_id"] == agent)
            .cloned()
            .unwrap_or_else(|| panic!("{agent} not listed: {listed}"))
    }
}

fn texts(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .map(|m| m["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn refused(result: Result<Value, BoardError>) -> (String, String) {
    match result {
        Err(e) => {
            let r = e.public();
            (r.code, r.detail.unwrap_or_default())
        }
        Ok(v) => panic!("the send was accepted: {v}"),
    }
}

/// A row admitted on `thread` that then detaches, and the row of the same
/// principal admitted on the same thread after it, through real attaches.
async fn takeover(f: &Fixture, thread: u32) -> (Row, Row, Value) {
    let a = f.register("alice", "earlier session", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(thread))).await;
    assert_eq!(attached["host"], json!({"kind": "t3", "generation": 1}));
    f.detach(&a, &attached, 'a').await;
    let b = f.register("alice", "later session", claude()).await;
    let taken = f.attach(&b, 'b', Some(route(thread))).await;
    assert_eq!(
        taken["host"],
        json!({"kind": "t3", "generation": 1}),
        "{taken}"
    );
    (a, b, taken)
}

/// Slice 1's starting failure: a send to the earlier address of a thread
/// another row of the same principal took over was accepted and never read.
/// Now it is refused with the cause and the address to use, and writes
/// nothing; a sender of another principal learns only the cause.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_send_to_a_succeeded_address_is_refused_with_the_successor() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let foreign = f.register("bob", "foreign peer", claude()).await;
    let (a, b, _) = takeover(&f, 101).await;
    assert_eq!(f.host_refused(&a.id).await.as_deref(), Some("superseded"));

    let before = f
        .count(
            "SELECT count(*) FROM coordination_messages WHERE sender_agent_id=$1",
            &peer.id,
        )
        .await;
    let events = f
        .count(
            "SELECT count(*) FROM coordination_events WHERE agent_id=$1",
            &peer.id,
        )
        .await;
    let (code, detail) = refused(f.try_send(&peer, &a.id, "after").await);
    assert_eq!(code, "recipient_superseded");
    assert!(
        detail.contains(&b.id) && detail.contains(&a.id),
        "the owner's sender is told the address to use: {detail}"
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM coordination_messages WHERE sender_agent_id=$1",
            &peer.id
        )
        .await,
        before,
        "a refusal stores no message"
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM coordination_events WHERE agent_id=$1",
            &peer.id
        )
        .await,
        events,
        "a refusal writes no event"
    );
    assert!(f.receive(&b).await.is_empty());

    // Another principal learns the cause, never the link to the new row.
    let (code, detail) = refused(f.try_send(&foreign, &a.id, "foreign").await);
    assert_eq!(code, "recipient_superseded");
    assert!(!detail.contains(&b.id), "{detail}");

    // A prefix of the old address is refused the same way.
    let (code, _) = refused(f.try_send(&peer, &a.id[..12], "prefix").await);
    assert_eq!(code, "recipient_superseded");

    // The new address works.
    f.send(&peer, &b.id, "to the new address").await;
    assert_eq!(
        texts(&f.receive(&b).await),
        vec!["succession proof to the new address".to_string()]
    );

    // The owner sees why the old row reads no mail; another principal sees
    // only that it is a T3 row; nobody sees the thread's ids.
    let mine = f.listed(&peer, &a.id).await;
    assert_eq!(mine["host_refused"], json!("superseded"), "{mine}");
    assert!(
        mine["host_refused_detail"]
            .as_str()
            .is_some_and(|d| d.contains("newer session")),
        "{mine}"
    );
    let theirs = f.listed(&foreign, &a.id).await;
    assert!(theirs.get("host_refused").is_none(), "{theirs}");
    for view in [mine.to_string(), theirs.to_string()] {
        assert!(!view.contains("mcp:00000000"), "{view}");
    }
    // A park on the superseded row gets no T3 line: the board no longer
    // rings it through T3 Code.
    let parked = f
        .call(
            "update",
            json!({"park_reason": "waiting_peer", "park_needs": "a reply"}),
            &a.h,
            "alice",
        )
        .await;
    assert!(parked.get("warning").is_none(), "{parked}");
}

/// M2: mail waiting on the earlier address moves to the successor once, one
/// acknowledgement settles it, the sender's history keeps the address it
/// wrote, a retry of the same request returns its receipt, and the
/// successor's reply to it reaches the sender.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn waiting_mail_moves_to_the_successor_once() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let a = f.register("alice", "earlier session", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(102))).await;
    let sent = f.send(&peer, &a.id, "waiting").await;
    assert_eq!(sent["recipient_agent_id"], json!(a.id));
    let message = sent["message_id"].as_str().unwrap().to_string();
    f.detach(&a, &attached, 'a').await;

    let b = f.register("alice", "later session", claude()).await;
    let taken = f.attach(&b, 'b', Some(route(102))).await;
    assert_eq!(taken["pending_count"], json!(1), "{taken}");
    let got = f.receive(&b).await;
    assert_eq!(texts(&got), vec!["succession proof waiting".to_string()]);
    assert_eq!(got[0]["message_id"], json!(message));
    assert_eq!(got[0]["addressed_to"], json!(a.id));
    assert_eq!(got[0]["recipient_agent_id"], json!(b.id));
    assert!(f.receive(&a).await.is_empty(), "no second copy on A");
    let moved = f
        .count(
            "SELECT count(*) FROM coordination_events WHERE event='mail_moved' AND message_id=$1",
            &message,
        )
        .await;
    assert_eq!(moved, 1, "the move is audited once");

    // The sender's retry of the same request answers with its receipt,
    // which names where the message is now.
    let replay = f.send(&peer, &a.id, "waiting").await;
    assert_eq!(replay["message_id"], json!(message));
    assert_eq!(replay["recipient_agent_id"], json!(b.id));

    // One acknowledgement settles it.
    let acked = f
        .call("ack", json!({"message_id": message}), &b.h, "alice")
        .await;
    assert!(acked["acknowledged_at"].is_number(), "{acked}");
    assert!(f.receive(&b).await.is_empty());

    // The successor's reply reaches the sender, and the sender's reply to a
    // mail from the earlier address may now go to the successor.
    f.call(
        "send",
        json!({"reply_to": message, "text": "reply from the thread", "request_id": "reply"}),
        &b.h,
        "alice",
    )
    .await;
    let back = f.receive(&peer).await;
    assert_eq!(texts(&back), vec!["reply from the thread".to_string()]);
    let earlier = f.register("alice", "earlier sender", claude()).await;
    let first = f.send(&a, &earlier.id, "from the earlier address").await;
    let first = first["message_id"].as_str().unwrap().to_string();
    let answer = f
        .try_call(
            "send",
            json!({"to": b.id, "reply_to": &first[..12], "text": "answer", "request_id": "ans"}),
            &earlier.h,
            "alice",
        )
        .await;
    assert!(answer.is_ok(), "{answer:?}");

    // History keeps the address the sender wrote, settled, also after the
    // message row is gone as prune deletes it (simulated).
    let entry = |h: &Value| {
        h["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["message_id"] == json!(message))
            .cloned()
            .unwrap()
    };
    let h = f.call("history", json!({}), &peer.h, "alice").await;
    let e = entry(&h);
    assert_eq!(e["recipient_agent_id"], json!(a.id), "{e}");
    assert_eq!(e["state"], json!("acknowledged"), "{e}");
    f.sql(
        "DELETE FROM coordination_messages WHERE message_id=$1",
        &[&message],
    )
    .await;
    let e = entry(&f.call("history", json!({}), &peer.h, "alice").await);
    assert_eq!(e["state"], json!("acknowledged"), "{e}");
}

/// The working control: the earlier row is released and nobody takes the
/// thread; its mail waits and it reads it when it attaches again.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn an_idle_release_keeps_mail_on_the_same_address() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let a = f.register("alice", "released session", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(103))).await;
    f.detach(&a, &attached, 'a').await;
    f.send(&peer, &a.id, "waiting").await;
    let back = f.attach(&a, 'c', Some(route(103))).await;
    assert_eq!(
        back["host"],
        json!({"kind": "t3", "generation": 1}),
        "{back}"
    );
    assert_eq!(f.host_refused(&a.id).await, None);
    let got = f.receive(&a).await;
    assert_eq!(texts(&got), vec!["succession proof waiting".to_string()]);
    assert!(got[0].get("addressed_to").is_none());
}

/// M6 and the alternation seen on a real host: A, then B, then C, then A
/// again. Each earlier address names the thread's current session, and the
/// returning row reads its own address again.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_chain_of_takeovers_names_the_current_session() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let (a, b, taken) = takeover(&f, 104).await;
    f.detach(&b, &taken, 'b').await;
    let c = f.register("alice", "third session", claude()).await;
    let third = f.attach(&c, 'c', Some(route(104))).await;
    assert_eq!(third["host"], json!({"kind": "t3", "generation": 1}));
    for old in [&a.id, &b.id] {
        let (code, detail) = refused(f.try_send(&peer, old, &format!("to {old}")).await);
        assert_eq!(code, "recipient_superseded");
        assert!(detail.contains(&c.id), "{detail}");
    }
    // The attach event names only the row it superseded now.
    let storage = f.service.snapshot().storage.unwrap();
    let payload: String = storage
        .client()
        .query_one(
            "SELECT payload FROM coordination_events WHERE agent_id=$1 AND event='attach' \
             ORDER BY seq DESC LIMIT 1",
            &[&c.id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        payload.contains(&b.id) && !payload.contains(&a.id),
        "{payload}"
    );

    // A comes back on the thread: it reads its own address again, and the
    // others now name A.
    f.detach(&c, &third, 'c').await;
    let back = f.attach(&a, 'd', Some(route(104))).await;
    assert_eq!(
        back["host"],
        json!({"kind": "t3", "generation": 2}),
        "{back}"
    );
    f.send(&peer, &a.id, "back").await;
    assert_eq!(
        texts(&f.receive(&a).await),
        vec!["succession proof back".to_string()]
    );
    for old in [&b.id, &c.id] {
        let (_, detail) = refused(f.try_send(&peer, old, &format!("again {old}")).await);
        assert!(detail.contains(&a.id), "{detail}");
    }
}

/// Fable's case and limitation (1): a row taken over while its lease still
/// runs keeps its mail, and a send to it is delivered to it, until the
/// lease has lapsed; then the successor's next heartbeat moves it. And a
/// session that started while the earlier one still looked attached
/// (`duplicate_route`) takes the mail over at its next attach.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn mail_moves_only_once_the_earlier_attachment_has_lapsed() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;

    // Window 1: B admitted while A's lease has seconds left (simulated).
    // Its own project, so its fan-out reaches no other test's rows.
    let a = f
        .register_in("alice", "earlier session", claude(), "window")
        .await;
    let attached = f.attach(&a, 'a', Some(route(105))).await;
    f.sql(
        "UPDATE coordination_agents SET lease_until=extract(epoch FROM now())+10 \
         WHERE agent_id=$1",
        &[&a.id],
    )
    .await;
    let b = f
        .register_in("alice", "later session", claude(), "window")
        .await;
    let taken = f.attach(&b, 'b', Some(route(105))).await;
    assert_eq!(taken["host"], json!({"kind": "t3", "generation": 1}));
    assert_eq!(f.host_refused(&a.id).await.as_deref(), Some("superseded"));
    // A fan-out never counts the superseded row, even while its lease runs.
    let burst = f
        .call(
            "send",
            json!({"to": "project:window", "text": "to the window", "request_id": "window"}),
            &peer.h,
            "alice",
        )
        .await;
    assert!(
        burst.to_string().contains(&b.id) && !burst.to_string().contains(&a.id),
        "{burst}"
    );
    assert_eq!(
        texts(&f.receive(&b).await),
        vec!["to the window".to_string()]
    );
    f.call(
        "ack",
        json!({"message_id": burst["receipts"][0]["message_id"]}),
        &b.h,
        "alice",
    )
    .await;
    let sent = f.send(&peer, &a.id, "still attached").await;
    assert_eq!(sent["recipient_agent_id"], json!(a.id));
    // A can still heartbeat, and reads its own mail.
    f.heartbeat(&a, &attached, 'a').await;
    assert!(f.receive(&b).await.is_empty(), "nothing taken from A");
    assert_eq!(
        texts(&f.receive(&a).await),
        vec!["succession proof still attached".to_string()]
    );
    // A stops without reading the next one; once its lease lapses, B's
    // heartbeat moves it.
    f.send(&peer, &a.id, "unread").await;
    f.lapse(&a.id).await;
    let beat = f.heartbeat(&b, &taken, 'b').await;
    assert!(
        beat["pending_count"].as_i64().unwrap() >= 1,
        "the heartbeat reports the moved mail: {beat}"
    );
    let got = texts(&f.receive(&b).await);
    assert!(
        got.contains(&"succession proof unread".to_string()),
        "{got:?}"
    );

    // Window 2: C starts while D still looks attached and is refused the
    // route; mail to D stays on D; at C's next attach after D lapsed, C is
    // admitted and the mail moves.
    let d = f.register("alice", "killed session", claude()).await;
    f.attach(&d, 'd', Some(route(106))).await;
    let c = f.register("alice", "quick restart", claude()).await;
    let early = f.attach(&c, 'c', Some(route(106))).await;
    assert_eq!(
        early["host"],
        json!({"kind": "t3", "refused": "duplicate_route"})
    );
    f.send(&peer, &d.id, "inside the window").await;
    f.lapse(&d.id).await;
    let later = f.attach(&c, 'c', Some(route(106))).await;
    assert_eq!(
        later["host"],
        json!({"kind": "t3", "generation": 1}),
        "{later}"
    );
    assert_eq!(
        texts(&f.receive(&c).await),
        vec!["succession proof inside the window".to_string()]
    );
}

/// The near misses that must never link two rows (M4, M7): a Codex row on
/// the thread (no route, slice 2), a row of another principal, a row on
/// another thread, a row refused the route, and the maintainer's mail,
/// which stays on the earlier address.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn rows_without_a_takeover_are_never_linked() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;

    // Slice 2: a Codex row holds no route, so a Claude row admitted on the
    // same thread succeeds nothing; mail to the Codex row stays on it.
    let x = f.register("alice", "codex session", codex()).await;
    let attached = f.attach(&x, 'x', Some(route(107))).await;
    assert_eq!(
        attached["host"],
        json!({"kind": "t3", "refused": "no_marker"})
    );
    f.detach(&x, &attached, 'x').await;
    let y = f.register("alice", "claude session", claude()).await;
    f.attach(&y, 'y', Some(route(107))).await;
    let sent = f.send(&peer, &x.id, "codex").await;
    assert_eq!(sent["recipient_agent_id"], json!(x.id));
    assert!(f.receive(&y).await.is_empty());

    // Another principal claiming the thread is refused and succeeds nobody.
    let a = f.register("alice", "alice session", claude()).await;
    let first = f.attach(&a, 'a', Some(route(108))).await;
    f.detach(&a, &first, 'a').await;
    let other = f.register("bob", "bob session", claude()).await;
    let claim = f.attach(&other, 'o', Some(route(108))).await;
    assert_eq!(
        claim["host"],
        json!({"kind": "t3", "refused": "duplicate_route"})
    );
    assert_eq!(f.host_refused(&a.id).await, None);
    f.send(&peer, &a.id, "kept").await;

    // A row of the same principal on another thread (a fork or delegated
    // child has its own thread) succeeds nobody.
    let fork = f.register("alice", "fork", claude()).await;
    f.attach(&fork, 'f', Some(route(109))).await;
    assert_eq!(f.host_refused(&a.id).await, None);
    f.send(&peer, &a.id, "kept again").await;
    assert_eq!(
        texts(&f.receive(&a).await),
        vec![
            "succession proof kept".to_string(),
            "succession proof kept again".to_string()
        ]
    );

    // The maintainer's mail (marked by SQL here, because the passkey
    // ceremony is out of reach of this fixture) stays on the earlier
    // address when the thread is taken over; agent mail moves.
    let m = f.register("alice", "maintained session", claude()).await;
    let attached = f.attach(&m, 'm', Some(route(110))).await;
    let signed = f.send(&peer, &m.id, "signed").await;
    f.send(&peer, &m.id, "plain").await;
    let signed = signed["message_id"].as_str().unwrap().to_string();
    f.sql(
        "UPDATE coordination_messages SET origin='maintainer' WHERE message_id=$1",
        &[&signed],
    )
    .await;
    f.detach(&m, &attached, 'm').await;
    let n = f.register("alice", "successor", claude()).await;
    let joined = f.attach(&n, 'n', Some(route(110))).await;
    // The current session is told that maintainer mail waits at the
    // earlier address, at attach, heartbeat and receive.
    let expected = json!([{"agent_id": m.id, "maintainer_pending": 1}]);
    let summary = |v: &Value| {
        json!(
            v["earlier_address_mail"]
                .as_array()
                .unwrap_or_else(|| panic!("no earlier_address_mail: {v}"))
                .iter()
                .map(|e| json!({"agent_id": e["agent_id"], "maintainer_pending": e["maintainer_pending"]}))
                .collect::<Vec<_>>()
        )
    };
    assert_eq!(summary(&joined), expected);
    assert!(
        joined["earlier_address_mail"][0]["note"]
            .as_str()
            .is_some_and(|n| n.contains(&m.id) && n.contains("resend")),
        "{joined}"
    );
    assert_eq!(summary(&f.heartbeat(&n, &joined, 'n').await), expected);
    let received = f.call("receive", json!({}), &n.h, "alice").await;
    assert_eq!(summary(&received), expected);
    // It is live state, not mail: nothing is queued on this address for it,
    // however often the session calls.
    assert_eq!(
        texts(received["messages"].as_array().unwrap()),
        vec!["succession proof plain".to_string()]
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM coordination_messages WHERE recipient_agent_id=$1",
            &n.id
        )
        .await,
        1
    );
    // A session that succeeds no row with such mail gets no field.
    let plain = f.call("receive", json!({}), &peer.h, "alice").await;
    assert!(plain.get("earlier_address_mail").is_none(), "{plain}");
    assert_eq!(
        f.count(
            "SELECT count(*) FROM coordination_messages WHERE recipient_agent_id=$1 \
             AND acknowledged_at IS NULL",
            &m.id
        )
        .await,
        1,
        "the maintainer's mail stays where it was signed for"
    );
    // Withdrawn (marked by SQL, as a withdrawal of unread mail does), it is
    // no longer worth a resend: the flag goes with it.
    f.sql(
        "UPDATE coordination_messages SET repudiated_at=created_at WHERE message_id=$1",
        &[&signed],
    )
    .await;
    let after = f.heartbeat(&n, &joined, 'n').await;
    assert!(after.get("earlier_address_mail").is_none(), "{after}");
}

/// A fan-out that reached both rows is not moved onto the successor a
/// second time, and the successor's attach still succeeds; a fan-out never
/// counts the earlier row as a recipient.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_fan_out_reaches_the_thread_once() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    // Its own project, because a fan-out reaches every attached row of one.
    let peer = f.register_in("alice", "peer", claude(), "fan-out").await;
    let a = f
        .register_in("alice", "earlier session", claude(), "fan-out")
        .await;
    let attached = f.attach(&a, 'a', Some(route(111))).await;
    let b = f
        .register_in("alice", "later session", claude(), "fan-out")
        .await;
    let plain = f.attach(&b, 'b', None).await;
    f.call(
        "send",
        json!({"to": "project:fan-out", "text": "to everyone", "request_id": "burst"}),
        &peer.h,
        "alice",
    )
    .await;
    f.detach(&a, &attached, 'a').await;
    f.detach(&b, &plain, 'b').await;
    let taken = f.attach(&b, 'c', Some(route(111))).await;
    assert_eq!(
        taken["host"],
        json!({"kind": "t3", "generation": 1}),
        "{taken}"
    );
    assert_eq!(texts(&f.receive(&b).await), vec!["to everyone".to_string()]);

    // A second fan-out: the superseded row is not a recipient.
    let burst = f
        .call(
            "send",
            json!({"to": "project:fan-out", "text": "again", "request_id": "burst2"}),
            &peer.h,
            "alice",
        )
        .await;
    assert!(!burst.to_string().contains(&a.id), "{burst}");
}

/// M3 and M5: a non-done park naming the earlier address in park_clear_by
/// may be cleared by the thread's current session; a done park's reopen
/// right stays exact.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn park_clear_by_follows_the_thread_for_a_live_park_only() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (a, b, _) = takeover(&f, 112).await;
    let other = f.register("alice", "unrelated", claude()).await;
    let w = f.register("alice", "parked worker", claude()).await;
    f.call(
        "update",
        json!({"park_reason": "waiting_peer", "park_needs": "a ruling", "park_clear_by": a.id}),
        &w.h,
        "alice",
    )
    .await;
    f.idle(&w.id).await;
    let unrelated = f.send(&other, &w.id, "unrelated").await;
    assert_eq!(
        unrelated["wake"]["decision"],
        json!("withheld"),
        "{unrelated}"
    );
    let cleared = f.send(&b, &w.id, "successor").await;
    assert_ne!(cleared["wake"]["decision"], json!("withheld"), "{cleared}");
    assert_ne!(
        cleared["wake"]["reason"],
        json!("need_not_cleared"),
        "{cleared}"
    );

    // A done park reopens only to its exact clearer.
    f.call(
        "update",
        json!({"park_reason": "done", "park_clear_by": a.id}),
        &w.h,
        "alice",
    )
    .await;
    f.idle(&w.id).await;
    let reopen = f
        .call(
            "send",
            json!({"to": w.id, "text": "reopen", "request_id": "reopen", "urgent": true}),
            &b.h,
            "alice",
        )
        .await;
    assert_eq!(reopen["wake"]["reason"], json!("parked_done"), "{reopen}");
}

/// Round 1 (Codex P2): a sender of another principal retrying a send whose
/// message moved learns nothing its board list does not show: the receipt
/// keeps the address it wrote.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_replay_names_the_new_address_only_to_who_may_see_it() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let foreign = f.register("bob", "foreign peer", claude()).await;
    let peer = f.register("alice", "peer", claude()).await;
    let a = f.register("alice", "earlier session", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(113))).await;
    let theirs = f.send(&foreign, &a.id, "foreign").await;
    let mine = f.send(&peer, &a.id, "own").await;
    f.detach(&a, &attached, 'a').await;
    let b = f.register("alice", "later session", claude()).await;
    f.attach(&b, 'b', Some(route(113))).await;
    let replay = f.send(&foreign, &a.id, "foreign").await;
    assert_eq!(replay["message_id"], theirs["message_id"]);
    assert_eq!(replay["recipient_agent_id"], json!(a.id), "{replay}");
    assert!(!replay.to_string().contains(&b.id), "{replay}");
    let own = f.send(&peer, &a.id, "own").await;
    assert_eq!(own["message_id"], mine["message_id"]);
    assert_eq!(own["recipient_agent_id"], json!(b.id), "{own}");
}

/// Round 1 (Codex P2): when the later session leaves the thread (it
/// attaches without a T3 route, for instance resumed outside T3 Code), the
/// earlier address still reads no mail; a send is refused with the cause.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn an_earlier_address_is_refused_after_the_thread_has_no_session() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let (a, b, taken) = takeover(&f, 114).await;
    f.detach(&b, &taken, 'b').await;
    let outside = f.attach(&b, 'c', None).await;
    assert!(outside.get("host").is_none(), "{outside}");
    assert_eq!(f.host_refused(&a.id).await.as_deref(), Some("superseded"));
    let (code, detail) = refused(f.try_send(&peer, &a.id, "nobody").await);
    assert_eq!(code, "recipient_superseded");
    assert!(detail.contains("no session runs"), "{detail}");
    assert!(!detail.contains(&b.id), "{detail}");
}

/// Round 1 (Codex P2): a fan-out the thread already settled (its later
/// session acknowledged its own copy) does not come back from the earliest
/// address at a second takeover.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_settled_fan_out_does_not_come_back_at_a_later_takeover() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register_in("alice", "peer", claude(), "settled").await;
    let a = f
        .register_in("alice", "earlier session", claude(), "settled")
        .await;
    let attached = f.attach(&a, 'a', Some(route(115))).await;
    let b = f
        .register_in("alice", "later session", claude(), "settled")
        .await;
    let plain = f.attach(&b, 'b', None).await;
    f.call(
        "send",
        json!({"to": "project:settled", "text": "to everyone", "request_id": "settled"}),
        &peer.h,
        "alice",
    )
    .await;
    f.detach(&a, &attached, 'a').await;
    f.detach(&b, &plain, 'b').await;
    let taken = f.attach(&b, 'c', Some(route(115))).await;
    let got = f.call("receive", json!({"ack": true}), &b.h, "alice").await;
    assert_eq!(
        texts(got["messages"].as_array().unwrap()),
        vec!["to everyone".to_string()]
    );
    f.detach(&b, &taken, 'c').await;
    let c = f
        .register_in("alice", "third session", claude(), "settled")
        .await;
    f.attach(&c, 'd', Some(route(115))).await;
    assert!(
        f.receive(&c).await.is_empty(),
        "the thread already settled that request"
    );
}
