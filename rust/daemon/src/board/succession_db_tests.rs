//! #2478: mail to a session's earlier board address after its T3 Code
//! thread comes back under a new address, through `dispatch` on a
//! disposable bank. Run through `python -m board.boundary --succession`.
//! Every takeover here comes from a real attach through the daemon; SQL only
//! ages a lease or send, makes a row idle, marks a message as the maintainer's,
//! deletes message and agent rows as prune would, or revokes and rebinds a row as
//! `pseudolife-mcp coordination-recovery` does, each said where it is done.
//! Ids are synthetic placeholders.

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

    /// What `pseudolife-mcp coordination-recovery recover` writes on a row
    /// (its statement, narrowed to `rows` because the tests of a selection
    /// share a bank).
    async fn recover(&self, rows: &[&Row]) {
        let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
        self.sql(
            "UPDATE coordination_agents SET credential_hash=NULL,wake_enabled=FALSE,\
             attachment_id=NULL,lease_until=NULL,generation=generation+1,\
             lifecycle='revoked' WHERE agent_id=ANY($1)",
            &[&ids],
        )
        .await;
    }

    /// What `coordination-recovery rebind` writes on one row. It issues a
    /// fresh credential; this one hashes the row's own again.
    async fn rebind(&self, row: &Row) {
        let hash = crate::board::canon::hash_text(&row.h["x-pl-agent-key"]);
        self.sql(
            "UPDATE coordination_agents SET credential_hash=$1,lifecycle='registered' \
             WHERE agent_id=$2 AND credential_hash IS NULL",
            &[&hash, &row.id],
        )
        .await;
    }

    /// The address a message is on now, and how often it was moved.
    async fn mail_on(&self, message: &Value) -> (String, i64) {
        let storage = self.service.snapshot().storage.unwrap();
        let row = storage
            .client()
            .query_one(
                "SELECT m.recipient_agent_id,(SELECT count(*) FROM coordination_events e \
                 WHERE e.event='mail_moved' AND e.message_id=m.message_id) \
                 FROM coordination_messages m WHERE m.message_id=$1",
                &[&message.as_str().unwrap()],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    }

    /// Peer mail and maintainer mail (marked by SQL, because the passkey
    /// ceremony is out of reach of this fixture) waiting on `to`.
    async fn waiting(&self, peer: &Row, to: &Row, request: &str) -> (Value, Value) {
        let plain = self.send(peer, &to.id, request).await["message_id"].clone();
        let signed = format!("{request} signed");
        let signed = self.send(peer, &to.id, &signed).await["message_id"].clone();
        self.sql(
            "UPDATE coordination_messages SET origin='maintainer' WHERE message_id=$1",
            &[&signed.as_str().unwrap()],
        )
        .await;
        (plain, signed)
    }

    /// A worker parked until `clearer` answers, long idle.
    async fn parked_on(&self, clearer: &Row) -> Row {
        let w = self.register("alice", "parked worker", claude()).await;
        self.call(
            "update",
            json!({"park_reason": "waiting_peer", "park_needs": "a ruling",
                   "park_clear_by": clearer.id}),
            &w.h,
            "alice",
        )
        .await;
        self.idle(&w.id).await;
        w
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

/// The earlier address can read its own mail while it is attached. A
/// duplicate offer on that same thread must not undo the last takeover.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_refused_return_keeps_the_predecessor_until_it_takes_over() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let foreign = f.register("bob", "foreign", claude()).await;
    let (a, b, taken) = takeover(&f, 202).await;
    let back = f.attach(&a, 'c', Some(route(202))).await;
    assert_eq!(
        back["host"],
        json!({"kind":"t3", "refused":"duplicate_route"})
    );
    let sent = f.send(&peer, &a.id, "attached").await;
    assert_eq!(sent["recipient_agent_id"], a.id);
    for view in [
        sent.clone(),
        f.listed(&peer, &a.id).await,
        f.listed(&foreign, &a.id).await,
    ] {
        let text = view.to_string();
        assert!(
            !text.contains("mcp:00000000") && !text.contains(ENV),
            "{view}"
        );
    }
    assert_eq!(f.receive(&a).await[0]["message_id"], sent["message_id"]);
    f.call(
        "ack",
        json!({"message_id": sent["message_id"]}),
        &a.h,
        "alice",
    )
    .await;
    let unread = f.send(&peer, &a.id, "waiting").await["message_id"].clone();
    f.heartbeat(&b, &taken, 'b').await;
    assert!(f.receive(&b).await.is_empty());
    assert_eq!(f.mail_on(&unread).await, (a.id.clone(), 0));

    f.detach(&a, &back, 'c').await;
    let (code, detail) = refused(f.try_send(&peer, &a.id, "late").await);
    assert_eq!(code, "recipient_superseded");
    assert!(detail.contains(&b.id), "{detail}");
    let (_, detail) = refused(f.try_send(&foreign, &a.id, "foreign").await);
    assert!(!detail.contains(&b.id), "{detail}");
    f.heartbeat(&b, &taken, 'b').await;
    let got = f.receive(&b).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["message_id"], unread);
    assert_eq!(got[0]["addressed_to"], a.id);
    assert_eq!(f.mail_on(&unread).await, (b.id.clone(), 1));

    f.lapse(&b.id).await;
    let reclaimed = f.attach(&a, 'd', Some(route(202))).await;
    assert_eq!(reclaimed["host"], json!({"kind":"t3", "generation":2}));
    let (_, detail) = refused(f.try_send(&peer, &b.id, "reversed").await);
    assert!(detail.contains(&a.id), "{detail}");
}

/// A duplicate offer alone establishes no link. An earlier address on a
/// different route cannot carry its old link over to the route it offered.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_refused_offer_does_not_create_or_transfer_a_link() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let holder = f.register("alice", "holder", claude()).await;
    f.attach(&holder, 'a', Some(route(203))).await;
    let mut other_env = route(205);
    other_env["env"] = json!("other-environment");
    let other = f.register("alice", "other environment", claude()).await;
    f.attach(&other, 'a', Some(other_env.clone())).await;
    let (thread, old_thread, _) = takeover(&f, 204).await;
    let (env, old_env, _) = takeover(&f, 205).await;
    let never = f.register("alice", "never held", claude()).await;
    let foreign = f.register("bob", "foreign", claude()).await;
    for (row, offer) in [
        (&never, route(203)),
        (&foreign, route(203)),
        (&thread, route(203)),
        (&env, other_env),
    ] {
        let back = f.attach(row, 'c', Some(offer)).await;
        assert_eq!(back["host"]["refused"], "duplicate_route");
        f.detach(row, &back, 'c').await;
        let sent = f.send(&peer, &row.id, &row.id).await;
        assert_eq!(sent["recipient_agent_id"], row.id);
    }
    for row in [&holder, &other, &old_thread, &old_env] {
        assert!(f.receive(row).await.is_empty());
    }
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

/// A move makes an older send visible after the reader's last cursor.
/// The sender and the reader both keep the original envelope after prune.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn history_includes_only_mail_moved_to_this_reader() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;
    let a = f.register("alice", "earlier", claude()).await;
    let b = f.register("alice", "reader", claude()).await;
    let other = f.register("alice", "other session", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(201))).await;
    let moved = f.send(&peer, &a.id, "moving").await["message_id"].clone();
    f.detach(&a, &attached, 'a').await;
    let before = f.send(&peer, &b.id, "before move").await;
    let first = f
        .call("history", json!({"peer": peer.id}), &b.h, "alice")
        .await;
    assert_eq!(first["messages"][0]["message_id"], before["message_id"]);

    let taken = f.attach(&b, 'b', Some(route(201))).await;
    let at_move = f.call("history", json!({}), &b.h, "alice").await;
    // Unacknowledged mail can follow the thread back to A, then to B
    // again. Neither address should get a second history entry.
    f.detach(&b, &taken, 'b').await;
    let back = f.attach(&a, 'c', Some(route(201))).await;
    let old = f.call("history", json!({}), &a.h, "alice").await;
    assert_eq!(old["messages"].as_array().unwrap().len(), 2, "{old}");
    f.detach(&a, &back, 'c').await;
    f.attach(&b, 'd', Some(route(201))).await;
    let again = f
        .call("history", json!({"after": at_move["after"]}), &b.h, "alice")
        .await;
    assert_eq!(again["messages"], json!([]));
    let got = f.receive(&b).await;
    let received = got.iter().find(|m| m["message_id"] == moved).unwrap();
    assert_eq!(received["addressed_to"], a.id);
    let ack = f
        .call("ack", json!({"message_id": moved}), &b.h, "alice")
        .await;
    let next = f
        .call(
            "history",
            json!({"peer": peer.id, "after": first["after"]}),
            &b.h,
            "alice",
        )
        .await;
    let check = |h: &Value| {
        let entries = h["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["message_id"] == moved)
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 1, "{h}");
        let e = entries[0];
        assert_eq!(e["recipient_agent_id"], a.id);
        assert_eq!(e["text"], "succession proof moving");
        assert_eq!(e["state"], "acknowledged");
        assert_eq!(e["acknowledged_at"], ack["acknowledged_at"]);
    };
    check(&next);
    // The last visible event is the move itself.
    let empty = f
        .call("history", json!({"after": next["after"]}), &b.h, "alice")
        .await;
    assert_eq!(empty["messages"], json!([]));
    for row in [
        &other,
        &f.register("bob", "different principal", claude()).await,
    ] {
        let h = f.call("history", json!({}), &row.h, row.principal).await;
        assert_eq!(h["messages"], json!([]));
    }
    let unrelated = f.send(&other, &b.id, "different peer").await;
    let last = f.send(&peer, &b.id, "after move").await;
    let filtered = f
        .call("history", json!({"peer": other.id}), &b.h, "alice")
        .await;
    assert_eq!(
        texts(filtered["messages"].as_array().unwrap()),
        vec!["succession proof different peer".to_string()]
    );
    let page = f
        .call(
            "history",
            json!({"peer": peer.id, "after": first["after"], "limit": 1}),
            &b.h,
            "alice",
        )
        .await;
    check(&page);
    assert_eq!(page["has_more"], true);
    let end = f
        .call(
            "history",
            json!({"peer": peer.id, "after": page["after"], "limit": 1}),
            &b.h,
            "alice",
        )
        .await;
    assert_eq!(end["messages"][0]["message_id"], last["message_id"]);
    assert_eq!(end["has_more"], false);

    // Simulate pruning both the live messages and the original recipient.
    f.sql(
        "DELETE FROM coordination_messages WHERE message_id=$1",
        &[&moved.as_str().unwrap()],
    )
    .await;
    f.sql(
        "DELETE FROM coordination_agents WHERE agent_id=$1",
        &[&a.id],
    )
    .await;
    let h = f.call("history", json!({}), &b.h, "alice").await;
    check(&h);
    let ids: Vec<_> = h["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["message_id"])
        .collect();
    assert_eq!(
        ids,
        [
            &before["message_id"],
            &moved,
            &unrelated["message_id"],
            &last["message_id"]
        ]
    );
    check(&f.call("history", json!({}), &peer.h, "alice").await);
}

/// The move belongs to the reader's principal. The send can belong to a
/// different principal, and its original date still governs retention.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn moved_mail_from_another_principal_ages_out_at_the_send_cutoff() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("bob", "sender", claude()).await;
    let a = f.register("alice", "earlier", claude()).await;
    let b = f.register("alice", "reader", claude()).await;
    let first = f.attach(&a, 'a', Some(route(206))).await;
    let old = f.send(&peer, &a.id, "older").await;
    let kept = f.send(&peer, &a.id, "retained").await;
    f.detach(&a, &first, 'a').await;
    f.attach(&b, 'b', Some(route(206))).await;
    let before = f.call("history", json!({}), &b.h, "alice").await;
    assert_eq!(before["messages"].as_array().unwrap().len(), 2, "{before}");
    let expired = before["retained_since"].as_f64().unwrap() - 1.0;
    let original = before["messages"][0]["created_at"].as_f64().unwrap();
    // Age only the original send, leaving both moves inside retention.
    let sql = "UPDATE coordination_events SET created_at=$1 WHERE event='send' AND message_id=$2";
    let id = old["message_id"].as_str().unwrap();
    f.sql(sql, &[&expired, &id]).await;
    let after = f.call("history", json!({}), &b.h, "alice").await;
    f.sql(sql, &[&original, &id]).await;
    assert_eq!(after["messages"].as_array().unwrap().len(), 1, "{after}");
    let entry = &after["messages"][0];
    assert_eq!(entry["message_id"], kept["message_id"]);
    assert_eq!(entry["sender_principal"], "bob");
    assert_eq!(entry["sender_agent_id"], peer.id);
    assert_eq!(entry["recipient_agent_id"], a.id);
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
    let history = f
        .call("history", json!({"peer": peer.id}), &n.h, "alice")
        .await;
    assert_eq!(
        texts(history["messages"].as_array().unwrap()),
        vec!["succession proof plain".to_string()]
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

/// The same after a database restore, with one of the thread's two addresses
/// rebound: it supplies its unread copy to a new session only if the earlier
/// address, which nobody rebound, had not acknowledged its own. Each read
/// after the takeover asks again, so the new session receives twice, with a
/// heartbeat between.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_revoked_address_s_acknowledgement_still_settles_a_fan_out() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    for (thread, acked_by, rebound, moves) in [
        (121, Some("earlier"), "holder", false),
        (122, Some("holder"), "earlier", true), // known limit, see `adopt`
        (123, None, "holder", true),
    ] {
        let project = format!("restored-{thread}");
        let peer = f.register_in("alice", "peer", claude(), &project).await;
        let earlier = f.register_in("alice", "earlier", claude(), &project).await;
        let attached = f.attach(&earlier, 'a', Some(route(thread))).await;
        let holder = f.register_in("alice", "holder", claude(), &project).await;
        let plain = f.attach(&holder, 'b', None).await;
        f.call(
            "send",
            json!({"to": format!("project:{project}"), "text": "to everyone",
                   "request_id": project}),
            &peer.h,
            "alice",
        )
        .await;
        let row = |name: &str| if name == "holder" { &holder } else { &earlier };
        if let Some(name) = acked_by {
            f.call("receive", json!({"ack": true}), &row(name).h, "alice")
                .await;
        }
        f.detach(&earlier, &attached, 'a').await;
        f.detach(&holder, &plain, 'b').await;
        let taken = f.attach(&holder, 'c', Some(route(thread))).await;
        f.detach(&holder, &taken, 'c').await;
        assert_eq!(
            f.host_refused(&earlier.id).await.as_deref(),
            Some("superseded")
        );

        f.recover(&[&earlier, &holder]).await;
        f.rebind(row(rebound)).await;
        let new = f.register_in("alice", "new", claude(), &project).await;
        let taken = f.attach(&new, 'd', Some(route(thread))).await;
        for read in ["first", "second"] {
            assert_eq!(
                texts(&f.receive(&new).await),
                vec!["to everyone".to_string(); usize::from(moves)],
                "acknowledged by {acked_by:?}, rebound {rebound}, {read} read"
            );
            f.heartbeat(&new, &taken, 'd').await;
        }
    }
}

/// A bank restored from a backup: `coordination-recovery recover` revoked an
/// address and the operator has not rebound it. Whether it still held its
/// thread's route in the backup or was already superseded there, a session
/// that comes back on the thread takes neither its mail nor its place.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_revoked_address_takes_no_part_until_it_is_rebound() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;

    // It held the route: the takeover clears its route fields, as it did
    // before #2478, and marks nothing.
    let a = f.register("alice", "revoked holder", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(116))).await;
    let (plain, signed) = f.waiting(&peer, &a, "held").await;
    f.detach(&a, &attached, 'a').await;
    let w = f.parked_on(&a).await;
    f.recover(&[&a]).await;
    let c = f.register("alice", "new session", claude()).await;
    let taken = f.attach(&c, 'c', Some(route(116))).await;
    assert_eq!(taken["host"], json!({"kind": "t3", "generation": 1}));
    assert_eq!(taken["pending_count"], json!(0), "{taken}");
    assert!(taken.get("earlier_address_mail").is_none(), "{taken}");
    assert_eq!(f.host_refused(&a.id).await, None);
    assert_eq!(
        f.count(
            "SELECT count(*) FROM coordination_agents WHERE agent_id=$1 AND host_kind IS NULL \
             AND host_thread_id IS NULL AND host_env IS NULL AND host_generation=1",
            &a.id
        )
        .await,
        1,
        "the route fields are cleared and the generation stays"
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM coordination_events WHERE event='attach' \
             AND payload LIKE '%host_displaced%' AND agent_id=$1",
            &c.id
        )
        .await,
        1,
        "the takeover is audited"
    );
    f.heartbeat(&c, &taken, 'c').await;
    assert!(f.receive(&c).await.is_empty());
    for message in [&plain, &signed] {
        assert_eq!(f.mail_on(message).await, (a.id.clone(), 0));
    }
    let (code, _) = refused(f.try_send(&peer, &a.id, "to the revoked").await);
    assert_eq!(code, "recipient_not_found");
    let kept = f.send(&c, &w.id, "not the clearer").await;
    assert_eq!(kept["wake"]["decision"], json!("withheld"), "{kept}");

    // It was superseded already. Its last seconds of attachment (simulated)
    // let mail be sent to it before the backup; the thread's session is
    // rebound and it is not.
    let (a, b, _) = takeover(&f, 117).await;
    let from_a = f.send(&a, &peer.id, "from the earlier").await["message_id"].clone();
    f.sql(
        "UPDATE coordination_agents SET attachment_id=$2,\
         lease_until=extract(epoch FROM now())+10 WHERE agent_id=$1",
        &[&a.id, &"a".repeat(32)],
    )
    .await;
    let (plain, signed) = f.waiting(&peer, &a, "superseded").await;
    let w = f.parked_on(&a).await;
    f.recover(&[&a, &b]).await;
    f.rebind(&b).await;
    assert_eq!(f.host_refused(&a.id).await.as_deref(), Some("superseded"));
    let got = f.call("receive", json!({}), &b.h, "alice").await;
    assert_eq!(got["messages"], json!([]), "{got}");
    assert!(got.get("earlier_address_mail").is_none(), "{got}");
    let kept = f.send(&b, &w.id, "not the clearer either").await;
    assert_eq!(kept["wake"]["decision"], json!("withheld"), "{kept}");
    let answer = f
        .try_call(
            "send",
            json!({"to": b.id, "reply_to": from_a, "text": "answer", "request_id": "ans"}),
            &peer.h,
            "alice",
        )
        .await;
    assert_eq!(refused(answer).0, "invalid_reply");
    let (code, _) = refused(f.try_send(&peer, &a.id, "to the superseded").await);
    assert_eq!(code, "recipient_not_found");
    let back = f.attach(&b, 'b', Some(route(117))).await;
    assert_eq!(back["pending_count"], json!(0), "{back}");
    assert!(back.get("earlier_address_mail").is_none(), "{back}");
    for message in [&plain, &signed] {
        assert_eq!(f.mail_on(message).await, (a.id.clone(), 0));
    }
}

/// Once the operator rebinds a revoked address, the ordinary rules hold for
/// it again: a later takeover supersedes it, and one superseded in the
/// backup is again its thread's earlier address. One rebound only after a
/// new session took its thread was not linked to it, so it keeps its mail.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession"]
async fn a_rebound_address_follows_the_ordinary_rules_again() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let peer = f.register("alice", "peer", claude()).await;

    // Rebound after the takeover: its own address, as before #2478.
    let a = f.register("alice", "rebound late", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(118))).await;
    let (plain, _) = f.waiting(&peer, &a, "late").await;
    f.detach(&a, &attached, 'a').await;
    f.recover(&[&a]).await;
    let c = f.register("alice", "new session", claude()).await;
    let taken = f.attach(&c, 'c', Some(route(118))).await;
    f.rebind(&a).await;
    f.heartbeat(&c, &taken, 'c').await;
    assert!(f.receive(&c).await.is_empty());
    assert_eq!(f.mail_on(&plain).await, (a.id.clone(), 0));
    f.send(&peer, &a.id, "late again").await;
    assert_eq!(
        texts(&f.receive(&a).await),
        vec![
            "succession proof late".to_string(),
            "succession proof late signed".to_string(),
            "succession proof late again".to_string()
        ]
    );

    // Rebound before the takeover: superseded, its mail moves, the
    // maintainer's stays and is flagged, and a send is refused.
    let a = f.register("alice", "rebound early", claude()).await;
    let attached = f.attach(&a, 'a', Some(route(119))).await;
    let (plain, signed) = f.waiting(&peer, &a, "early").await;
    f.detach(&a, &attached, 'a').await;
    f.recover(&[&a]).await;
    f.rebind(&a).await;
    let c = f.register("alice", "new session", claude()).await;
    let taken = f.attach(&c, 'c', Some(route(119))).await;
    assert_eq!(f.host_refused(&a.id).await.as_deref(), Some("superseded"));
    assert_eq!(taken["pending_count"], json!(1), "{taken}");
    assert_eq!(taken["earlier_address_mail"][0]["agent_id"], json!(a.id));
    assert_eq!(f.mail_on(&plain).await, (c.id.clone(), 1));
    assert_eq!(f.mail_on(&signed).await, (a.id.clone(), 0));
    let (code, detail) = refused(f.try_send(&peer, &a.id, "early again").await);
    assert_eq!(code, "recipient_superseded");
    assert!(detail.contains(&c.id), "{detail}");

    // Superseded in the backup, both rebound: the link is back.
    let (a, b, _) = takeover(&f, 120).await;
    f.sql(
        "UPDATE coordination_agents SET attachment_id=$2,\
         lease_until=extract(epoch FROM now())+10 WHERE agent_id=$1",
        &[&a.id, &"a".repeat(32)],
    )
    .await;
    let (plain, _) = f.waiting(&peer, &a, "both").await;
    let w = f.parked_on(&a).await;
    f.recover(&[&a, &b]).await;
    f.rebind(&a).await;
    f.rebind(&b).await;
    assert_eq!(
        texts(&f.receive(&b).await),
        vec!["succession proof both".to_string()]
    );
    assert_eq!(f.mail_on(&plain).await, (b.id.clone(), 1));
    let cleared = f.send(&b, &w.id, "the clearer").await;
    assert_ne!(cleared["wake"]["decision"], json!("withheld"), "{cleared}");
    let (code, _) = refused(f.try_send(&peer, &a.id, "both again").await);
    assert_eq!(code, "recipient_superseded");
}
