//! Spec 2026-12-09 board wake, phase 2a, through `dispatch` on a disposable
//! bank: the two-step agreement (§4.1) and the turn counters it rests on
//! (§4.5). Run through `python -m board.boundary --t3-rings` (the test
//! PostgreSQL and the offline embedding fixture). Ids are synthetic.

use crate::auth::{PrincipalStore, StoredPrincipal};
use crate::board::Board;
use crate::config::DaemonEnv;
use crate::service::Service;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const OTHER_ENV: &str = "00000000-0000-4000-8000-0000000000e2";

type Headers = HashMap<String, String>;

fn claude() -> Value {
    json!({"pull": true, "channel": false, "resumable": true, "ring": true})
}

fn route() -> Value {
    json!({"kind": "t3", "thread_id": THREAD, "env": ENV})
}

fn tag(c: char) -> String {
    c.to_string().repeat(32)
}

/// `alice` is a stored owner principal; `bob` is a stored principal that is
/// not the owner's (an invited friend).
fn principals() -> Arc<PrincipalStore> {
    let store = PrincipalStore::new();
    let stored = |name: &str, owned: bool| StoredPrincipal {
        principal: name.into(),
        token_hash: Some(format!("{name:0>64}")),
        tier: None,
        board: true,
        revoked: false,
        owned,
    };
    store.finish_refresh(
        store.begin_refresh(),
        vec![stored("alice", true), stored("bob", false)],
        None,
    );
    Arc::new(store)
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
            principals(),
        );
        Self { service, board }
    }

    async fn call(&self, action: &str, p: Value, h: &Headers, principal: &str) -> Value {
        self.board
            .dispatch(action, p.as_object().unwrap().clone(), h, principal)
            .await
            .unwrap_or_else(|e| panic!("{action}: {e:?}"))
    }

    async fn refused(&self, action: &str, p: Value, h: &Headers, principal: &str) -> String {
        let p: Map<String, Value> = p.as_object().unwrap().clone();
        match self.board.dispatch(action, p, h, principal).await {
            Ok(v) => panic!("{action} was not refused: {v}"),
            Err(e) => e.public().code,
        }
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

    async fn column(&self, agent: &str, name: &str) -> Value {
        let storage = self.service.snapshot().storage.unwrap();
        let row = storage
            .client()
            .query_one(
                &format!("SELECT to_jsonb({name}) FROM coordination_agents WHERE agent_id=$1"),
                &[&agent],
            )
            .await
            .unwrap();
        row.get::<_, Option<tokio_postgres::types::Json<Value>>>(0)
            .map_or(Value::Null, |j| j.0)
    }

    /// The row as another row of `principal` sees it on the list (the list
    /// leaves out the caller's own row).
    async fn listed(&self, _h: &Headers, principal: &str, agent: &str) -> Value {
        let (_, observer) = self.register(principal, "observer", json!({})).await;
        let listed = self.call("agents", json!({}), &observer, principal).await;
        listed["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agent_id"] == agent)
            .cloned()
            .unwrap_or_else(|| panic!("{agent} not listed for {principal}: {listed}"))
    }
}

fn beat(attached: &Value, attachment: char, extra: Value) -> Value {
    let mut p = json!({"attachment_id": tag(attachment), "generation": attached["generation"]});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_agreement_through_dispatch() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();

    // Test 7: an admitted route, an accepted executor and a stand-down attach
    // are not enough before the first owned turn end.
    let (r, rh) = f.register("alice", "recipient", claude()).await;
    let attached = f
        .call(
            "attach",
            json!({"attachment_id": tag('a'), "host": route(), "stand_down": true,
                   "executor": {"env": ENV}, "turn": 3,
                   // An end left by an earlier process: another tag.
                   "turn_end": {"turn": 2, "attachment": tag('9'), "generation": 4}}),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(attached["host"], json!({"kind": "t3", "generation": 1}));
    assert!(attached.get("ring_offer").is_none(), "{attached}");
    assert!(attached.get("ring_via").is_none(), "{attached}");
    assert_eq!(f.column(&r, "executor_env").await, json!(ENV));
    assert_eq!(f.column(&r, "t3_turn").await, json!(3));
    assert_eq!(f.column(&r, "t3_end_turn").await, Value::Null);
    let own = f.listed(&rh, "alice", &r).await;
    assert_eq!(own["ring_path"], json!("listener"));
    assert_eq!(own["ring_path_reason"], json!("no_turn_report"));

    // The first owned end: the offer rides on that heartbeat's reply.
    let offered = f
        .call(
            "heartbeat",
            beat(
                &attached,
                'a',
                json!({"turn": 3, "turn_end": {"turn": 3, "attachment": tag('a')}}),
            ),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(offered["ring_offer"], json!({"generation": 1}), "{offered}");
    assert_eq!(f.column(&r, "ring_mode").await, json!("listener"));

    // A binding for another generation confirms nothing.
    let stale = f
        .call(
            "heartbeat",
            beat(&attached, 'a', json!({"binding": 2})),
            &rh,
            "alice",
        )
        .await;
    assert!(stale.get("ring_via").is_none(), "{stale}");
    assert_eq!(f.column(&r, "ring_mode").await, json!("listener"));

    // Confirm: ring_via, and every later reply repeats it.
    let confirmed = f
        .call(
            "heartbeat",
            beat(&attached, 'a', json!({"binding": 1})),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(confirmed["ring_via"], json!("t3"), "{confirmed}");
    assert!(confirmed.get("ring_offer").is_none());
    assert_eq!(f.column(&r, "ring_mode").await, json!("t3"));
    let plain = f
        .call("heartbeat", beat(&attached, 'a', json!({})), &rh, "alice")
        .await;
    assert_eq!(plain["ring_via"], json!("t3"));
    assert_eq!(f.listed(&rh, "alice", &r).await["ring_path"], json!("t3"));

    // A recovery re-attach that confirms keeps the mode.
    let again = f
        .call(
            "attach",
            json!({"attachment_id": tag('a'), "host": route(), "stand_down": true,
                   "executor": {"env": ENV}, "binding": 1}),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(again["ring_via"], json!("t3"), "{again}");

    // An older shim resuming the row (no stand_down) withdraws, and the
    // offer must be earned again by the new attachment's own turn end.
    f.call(
        "detach",
        json!({"attachment_id": tag('a'), "generation": again["generation"]}),
        &rh,
        "alice",
    )
    .await;
    let older = f
        .call(
            "attach",
            json!({"attachment_id": tag('b'), "host": route()}),
            &rh,
            "alice",
        )
        .await;
    assert!(older.get("ring_via").is_none(), "{older}");
    assert_eq!(f.column(&r, "ring_mode").await, json!("listener"));
    assert_eq!(f.column(&r, "t3_attachment").await, json!(tag('b')));
    assert_eq!(f.column(&r, "t3_end_turn").await, Value::Null);

    // stand_down false on a heartbeat withdraws a confirmed row.
    f.call(
        "detach",
        json!({"attachment_id": tag('b'), "generation": older["generation"]}),
        &rh,
        "alice",
    )
    .await;
    let third = f
        .call(
            "attach",
            json!({"attachment_id": tag('c'), "host": route(), "stand_down": true,
                   "executor": {"env": ENV},
                   "turn_end": {"turn": 5, "attachment": tag('c')}}),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(third["ring_offer"], json!({"generation": 1}), "{third}");
    let on = f
        .call(
            "heartbeat",
            beat(&third, 'c', json!({"binding": 1})),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(on["ring_via"], json!("t3"));
    let off = f
        .call(
            "heartbeat",
            beat(&third, 'c', json!({"stand_down": false})),
            &rh,
            "alice",
        )
        .await;
    assert!(
        off.get("ring_via").is_none() && off.get("ring_offer").is_none(),
        "{off}"
    );
    assert_eq!(f.column(&r, "ring_mode").await, json!("listener"));
    assert_eq!(
        f.listed(&rh, "alice", &r).await["ring_path_reason"],
        json!("stand_down_declined")
    );

    // Near-miss: a non-owner principal's declaration is not accepted, so an
    // admitted route with a turn end is never offered.
    let (b, bh) = f.register("bob", "friend", claude()).await;
    let friend_thread = json!({"kind": "t3", "thread_id": "friend-thread", "env": ENV});
    let fa = f
        .call(
            "attach",
            json!({"attachment_id": tag('d'), "host": friend_thread, "stand_down": true,
                   "executor": {"env": ENV}, "turn_end": {"turn": 1, "attachment": tag('d')}}),
            &bh,
            "bob",
        )
        .await;
    assert_eq!(fa["host"], json!({"kind": "t3", "generation": 1}));
    assert!(fa.get("ring_offer").is_none(), "{fa}");
    assert_eq!(f.column(&b, "executor_env").await, Value::Null);
    assert_eq!(
        f.listed(&bh, "bob", &b).await["ring_path_reason"],
        json!("no_executor")
    );

    // Near-miss: an owner's executor for another environment is accepted
    // but does not carry this route, so no offer either.
    let (o, oh) = f.register("alice", "elsewhere", claude()).await;
    let other_thread = json!({"kind": "t3", "thread_id": "other-thread", "env": ENV});
    let oa = f
        .call(
            "attach",
            json!({"attachment_id": tag('e'), "host": other_thread, "stand_down": true,
                   "executor": {"env": OTHER_ENV},
                   "turn_end": {"turn": 1, "attachment": tag('e')}}),
            &oh,
            "alice",
        )
        .await;
    assert!(oa.get("ring_offer").is_none(), "{oa}");
    assert_eq!(f.column(&o, "executor_env").await, json!(OTHER_ENV));

    // Shapes the hooks never write are refused with their own codes.
    assert_eq!(
        f.refused(
            "heartbeat",
            beat(&oa, 'e', json!({"turn_end": {"turn": 1, "generation": 2}})),
            &oh,
            "alice"
        )
        .await,
        "invalid_turn_end"
    );
    assert_eq!(
        f.refused(
            "heartbeat",
            beat(&oa, 'e', json!({"binding": 0})),
            &oh,
            "alice"
        )
        .await,
        "invalid_binding"
    );
    // Near-miss: heartbeat takes no executor declaration.
    assert_eq!(
        f.refused(
            "heartbeat",
            beat(&oa, 'e', json!({"executor": {"env": ENV}})),
            &oh,
            "alice"
        )
        .await,
        "unexpected_parameter"
    );
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_turn_end_post_through_the_store() {
    use crate::board::t3::TurnEnd;
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (r, rh) = f.register("alice", "poster", claude()).await;
    let route = json!({"kind": "t3", "thread_id": "post-thread", "env": ENV});
    let attached = f
        .call(
            "attach",
            json!({"attachment_id": tag('a'), "host": route, "stand_down": true,
                   "executor": {"env": ENV}, "turn": 7}),
            &rh,
            "alice",
        )
        .await;
    let post = |end: TurnEnd, principal: &'static str| {
        let agent = r.clone();
        f.board.with_store(move |store, client| {
            Box::pin(async move { store.turn_end(client, &agent, principal, &end).await })
        })
    };
    let end = |turn: i64, c: char| TurnEnd {
        turn,
        attachment: Some(tag(c)),
        generation: None,
        failure: false,
    };
    // Another principal, or another attachment's tag, records nothing.
    assert_eq!(
        post(end(7, 'a'), "bob").await.unwrap()["recorded"],
        json!(false)
    );
    assert_eq!(
        post(end(7, 'b'), "alice").await.unwrap()["recorded"],
        json!(false)
    );
    assert_eq!(f.column(&r, "t3_end_turn").await, Value::Null);
    // The current attachment's end is recorded once; the offer then rides on
    // the next heartbeat.
    assert_eq!(
        post(end(7, 'a'), "alice").await.unwrap()["recorded"],
        json!(true)
    );
    assert_eq!(
        post(end(7, 'a'), "alice").await.unwrap()["recorded"],
        json!(false)
    );
    assert_eq!(f.column(&r, "t3_end_turn").await, json!(7));
    assert_eq!(f.column(&r, "t3_reported").await, json!(true));
    let offered = f
        .call("heartbeat", beat(&attached, 'a', json!({})), &rh, "alice")
        .await;
    assert_eq!(offered["ring_offer"], json!({"generation": 1}), "{offered}");
    // Detached, the post is refused: no attachment is current.
    f.call(
        "detach",
        json!({"attachment_id": tag('a'), "generation": attached["generation"]}),
        &rh,
        "alice",
    )
    .await;
    assert_eq!(
        post(end(8, 'a'), "alice").await.unwrap()["recorded"],
        json!(false)
    );
}

/// A recipient of `alice` on the T3 path for `thread`: attached, its first
/// turn ended, the offer confirmed. Returns its id, headers and attach reply.
async fn on_t3_path(f: &Fixture, thread: &str, attachment: char) -> (String, Headers, Value) {
    let (r, rh) = f.register("alice", "recipient", claude()).await;
    let host = json!({"kind": "t3", "thread_id": thread, "env": ENV});
    let attached = f
        .call(
            "attach",
            json!({"attachment_id": tag(attachment), "host": host, "stand_down": true,
                   "executor": {"env": ENV}, "turn": 1,
                   "turn_end": {"turn": 1, "attachment": tag(attachment)}}),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(
        attached["ring_offer"],
        json!({"generation": 1}),
        "{attached}"
    );
    let on = f
        .call(
            "heartbeat",
            beat(&attached, attachment, json!({"binding": 1})),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(on["ring_via"], json!("t3"), "{on}");
    (r, rh, attached)
}

/// The claim on `to`'s ring in a reply, or null. Tests share the bank and
/// any owner executor's settle may originate another test's lease grant
/// (§4.6), so a reply may carry claims for other recipients too.
fn claim_to(reply: &Value, to: &str) -> Value {
    reply["host_claims"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["agent_id"] == json!(to)))
        .cloned()
        .unwrap_or(Value::Null)
}

fn mail(to: &str, request: &str) -> Value {
    json!({"to": to, "text": format!("t3 ring test {request}"), "request_id": request})
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_ring_from_send_to_sent() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000002";
    let (r, rh, attached) = on_t3_path(&f, thread, 'e').await;
    // Parked for anyone, so plain mail rings (an unparked row takes only
    // urgent mail, test 24), then released.
    f.call(
        "update",
        json!({"park_reason": "waiting_peer", "park_needs": "a review", "park_clear_by": "anyone"}),
        &rh,
        "alice",
    )
    .await;
    f.call(
        "detach",
        json!({"attachment_id": tag('e'), "generation": attached["generation"]}),
        &rh,
        "alice",
    )
    .await;

    // A session of the same principal on the same machine declared an
    // executor, so its send carries the claim (§4.3 the originator).
    let (s, mut sh) = f.register("alice", "sender", claude()).await;
    f.call(
        "attach",
        json!({"attachment_id": tag('f'), "executor": {"env": ENV}}),
        &sh,
        "alice",
    )
    .await;
    strips(&mut sh);
    let sent = f.call("send", mail(&r, "ring-one"), &sh, "alice").await;
    assert_eq!(sent["wake"]["route"], json!("t3"), "{sent}");
    assert_eq!(sent["wake"]["decision"], json!("pending"), "{sent}");
    assert_eq!(sent["wake"]["reason"], json!("host_starting"), "{sent}");
    let claims = sent["host_claims"].as_array().expect("the sender's claim");
    assert_eq!(claims.len(), 1, "{sent}");
    let claim = &claims[0];
    assert_eq!(claim["agent_id"], json!(r));
    assert_eq!(claim["thread_id"], json!(thread));
    assert_eq!(claim["env"], json!(ENV));
    assert_eq!(claim["generation"], json!(1));
    assert_eq!(claim["count"], json!(1));
    let report = |state: &str, extra: Value| {
        let mut p = json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": state});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };

    // Refused and changing nothing: another principal, another session of
    // the same principal, an old token, a transition the table forbids.
    let (_, bh) = f.register("bob", "friend", claude()).await;
    assert_eq!(
        f.refused("host_report", report("spawning", json!({})), &bh, "bob")
            .await,
        "host_report_refused"
    );
    let (_, oh) = f.register("alice", "other", claude()).await;
    assert_eq!(
        f.refused("host_report", report("spawning", json!({})), &oh, "alice")
            .await,
        "host_report_refused"
    );
    let mut old = report("spawning", json!({}));
    old["token"] = json!(tag('0'));
    assert_eq!(
        f.refused("host_report", old, &sh, "alice").await,
        "host_report_refused"
    );
    assert_eq!(
        f.refused("host_report", report("sent", json!({})), &sh, "alice")
            .await,
        "host_report_refused"
    );

    // The fence, then the CLI's answer.
    let fence = f
        .call("host_report", report("spawning", json!({})), &sh, "alice")
        .await;
    assert_eq!(fence["launch"], json!(true), "{fence}");
    assert_eq!(fence["receipt"]["reason"], json!("host_starting"));
    let done = f
        .call(
            "host_report",
            report("sent", json!({"run_id": "run-1"})),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(done["state"], json!("sent"), "{done}");
    assert_eq!(done["receipt"]["decision"], json!("rung"));
    assert_eq!(done["receipt"]["reason"], json!("host_sent"));

    // A replay issues no claim and returns the receipt the ring has now; the
    // stored decision stays `rung` without `queued`.
    let replay = f.call("send", mail(&r, "ring-one"), &sh, "alice").await;
    assert_eq!(replay["wake"]["reason"], json!("host_sent"), "{replay}");
    assert!(replay.get("host_claims").is_none());
    let storage = f.service.snapshot().storage.unwrap();
    let stored: tokio_postgres::types::Json<Value> = storage
        .client()
        .query_one(
            "SELECT wake FROM coordination_messages WHERE message_id=$1",
            &[&sent["message_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored.0["decision"], json!("rung"));
    assert!(stored.0.get("queued").is_none(), "{}", stored.0);
    assert_eq!(stored.0["receipt"]["reason"], json!("host_sent"));

    // A second ring while the first covers: held, no claim; acknowledging
    // its mail satisfies it.
    let second = f.call("send", mail(&r, "ring-two"), &sh, "alice").await;
    assert_eq!(second["wake"]["reason"], json!("held"), "{second}");
    assert!(second.get("host_claims").is_none(), "{second}");
    f.call(
        "ack",
        json!({"message_id": second["message_id"]}),
        &rh,
        "alice",
    )
    .await;
    let again = f.call("send", mail(&r, "ring-two"), &sh, "alice").await;
    assert_eq!(again["wake"]["decision"], json!("not_needed"), "{again}");
    assert_eq!(again["wake"]["reason"], json!("host_satisfied"), "{again}");

    // The listener never serves a T3 ring.
    let wake: i64 = storage
        .client()
        .query_one(
            "SELECT count(*) FROM coordination_wakes WHERE recipient_agent_id=$1 \
             AND served_at IS NOT NULL AND coalesce(route,'listener')='listener'",
            &[&r],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(wake, 0);
    let _ = s;
}

impl Fixture {
    async fn rows(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> Vec<tokio_postgres::Row> {
        let storage = self.service.snapshot().storage.unwrap();
        storage.client().query(sql, params).await.unwrap()
    }

    /// `(route, host_state, claim_token, origin, cap_reserved)` of each ring
    /// to `agent`, oldest first.
    async fn rings(
        &self,
        agent: &str,
    ) -> Vec<(
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
    )> {
        self.rows(
            "SELECT route,host_state,claim_token,origin_agent_id,cap_reserved \
             FROM coordination_wakes WHERE recipient_agent_id=$1 ORDER BY wake_id",
            &[&agent],
        )
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect()
    }
}

/// Park `agent` for anyone, so plain mail rings it, then release it.
async fn park_and_release(f: &Fixture, h: &Headers, attached: &Value, attachment: char) {
    f.call(
        "update",
        json!({"park_reason": "waiting_peer", "park_needs": "a review", "park_clear_by": "anyone"}),
        h,
        "alice",
    )
    .await;
    f.call(
        "detach",
        json!({"attachment_id": tag(attachment), "generation": attached["generation"]}),
        h,
        "alice",
    )
    .await;
}

/// A session of `alice` on this machine with an accepted executor, whose
/// client runs its claims and strips them from results.
async fn executor(f: &Fixture, label: &str, attachment: char) -> (String, Headers) {
    let (s, mut sh) = f.register("alice", label, claude()).await;
    f.call(
        "attach",
        json!({"attachment_id": tag(attachment), "executor": {"env": ENV}}),
        &sh,
        "alice",
    )
    .await;
    strips(&mut sh);
    (s, sh)
}

/// The header of a client that runs its T3 claims and strips them (§4.4).
fn strips(h: &mut Headers) {
    h.insert(
        crate::board::dispatch::HOST_CLAIMS_HEADER.into(),
        crate::board::dispatch::HOST_CLAIMS_STRIP.into(),
    );
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_takeover_moves_the_old_holders_rings_to_the_listener() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000003";
    let host = json!({"kind": "t3", "thread_id": thread, "env": ENV});
    let (r, rh, attached) = on_t3_path(&f, thread, '1').await;
    park_and_release(&f, &rh, &attached, '1').await;
    let (_, sh) = executor(&f, "sender", '2').await;
    let sent = f.call("send", mail(&r, "takeover-one"), &sh, "alice").await;
    let claim = claim_to(&sent, &r);
    assert_eq!(claim["agent_id"], json!(r), "{sent}");
    assert_eq!(f.rings(&r).await[0].1.as_deref(), Some("claimed"));

    // Near-miss: a row of another principal claiming the pair is refused and
    // changes nothing on the holder.
    let (_, bh) = f.register("bob", "friend", claude()).await;
    let foreign = f
        .call(
            "attach",
            json!({"attachment_id": tag('3'), "host": host, "stand_down": true}),
            &bh,
            "bob",
        )
        .await;
    assert_eq!(
        foreign["host"],
        json!({"kind": "t3", "refused": "duplicate_route"}),
        "{foreign}"
    );
    assert_eq!(f.column(&r, "ring_mode").await, json!("t3"));
    assert_eq!(f.rings(&r).await[0].1.as_deref(), Some("claimed"));

    // A newer row of the same principal takes the route over: the old
    // holder's mode is withdrawn and its ring moves to the listener with its
    // token cleared (ruling q10 b).
    let (n, nh) = f.register("alice", "newer", claude()).await;
    let newer = f
        .call(
            "attach",
            json!({"attachment_id": tag('4'), "host": host, "stand_down": true,
                   "executor": {"env": ENV}, "turn": 1}),
            &nh,
            "alice",
        )
        .await;
    assert_eq!(newer["host"]["kind"], json!("t3"), "{newer}");
    assert!(newer["host"].get("refused").is_none(), "{newer}");
    assert_eq!(f.column(&r, "ring_mode").await, json!("listener"));
    let rings = f.rings(&r).await;
    assert_eq!(rings.len(), 1);
    assert_eq!(rings[0].0.as_deref(), Some("listener"));
    assert_eq!(rings[0].1, None);
    assert_eq!(rings[0].2, None);

    // The old claim can no longer fence a launch.
    assert_eq!(
        f.refused(
            "host_report",
            json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": "spawning"}),
            &sh,
            "alice"
        )
        .await,
        "host_report_refused"
    );
    // The old holder was released, so its unread mail moved to the newer
    // row with the takeover (#2478), and a replay of the send says so: no
    // T3 ring, and the message's mailbox is the newer row's.
    let replay = f.call("send", mail(&r, "takeover-one"), &sh, "alice").await;
    assert_eq!(replay["recipient_agent_id"], json!(n), "{replay}");
    assert_eq!(
        replay["wake"]["reason"],
        json!("moved_to_successor"),
        "{replay}"
    );
    assert!(replay["wake"].get("route").is_none(), "{replay}");
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_settle_grants_a_parked_waiter_only_through_a_carrier_with_a_cap_slot() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000004";
    let lease = "claim:t3-settle-test";
    let (r, rh, attached) = on_t3_path(&f, thread, '5').await;
    let (_, hh) = f.register("alice", "holder", claude()).await;
    f.call("attach", json!({"attachment_id": tag('6')}), &hh, "alice")
        .await;
    let held = f
        .call("lease", json!({"name": lease, "ttl": 600}), &hh, "alice")
        .await;
    assert_eq!(held["state"], json!("held"), "{held}");
    let queued = f
        .call("lease", json!({"name": lease, "ttl": 600}), &rh, "alice")
        .await;
    assert_eq!(
        queued["holder"]["agent_id"], held["holder"]["agent_id"],
        "{queued}"
    );
    assert_ne!(queued["position"], Value::Null, "{queued}");
    park_and_release(&f, &rh, &attached, '5').await;
    let fr = &f;
    let grants = |agent: String| async move {
        fr.rows(
            "SELECT payload FROM coordination_events WHERE event='lease_grant' AND agent_id=$1",
            &[&agent],
        )
        .await
        .len()
    };
    let waiting = |agent: String| async move {
        fr.rows(
            "SELECT 1 FROM coordination_lease_waiters WHERE name=$1 AND agent_id=$2",
            &[&lease, &agent],
        )
        .await
        .len()
    };

    // A releaser that declared no executor cannot carry the grant's ring:
    // the waiter is passed over and keeps its ticket.
    f.call("release", json!({"name": lease}), &hh, "alice")
        .await;
    assert_eq!(grants(r.clone()).await, 0);
    assert_eq!(waiting(r.clone()).await, 1);

    // An executor's settle with the thread's cap spent passes it over too.
    let storage = f.service.snapshot().storage.unwrap();
    let now = crate::board::store::now();
    for i in 0..12 {
        storage
            .client()
            .execute(
                "INSERT INTO coordination_wakes (recipient_agent_id,sender_agent_id,message_id,\
                 decision,reason,ring_at,created_at,route,host_state,cap_charged,cap_env,\
                 cap_thread,spawned_at) VALUES ('cap-filler','cap-filler',$1,'rung','mail',\
                 $2,$2,'t3','sent',true,$3,$4,$2)",
                &[&format!("cap-filler-{i}"), &now, &ENV, &thread],
            )
            .await
            .unwrap();
    }
    let (e, eh) = executor(&f, "carrier", '7').await;
    f.call("agents", json!({}), &eh, "alice").await;
    assert_eq!(grants(r.clone()).await, 0);
    assert_eq!(waiting(r.clone()).await, 1);

    // One slot free: granted, the slot reserved and the originator recorded
    // on the grant's ring, which the originator is then handed as a claim.
    storage
        .client()
        .execute(
            "DELETE FROM coordination_wakes WHERE message_id='cap-filler-0'",
            &[],
        )
        .await
        .unwrap();
    let granted = f.call("agents", json!({}), &eh, "alice").await;
    let events = f
        .rows(
            "SELECT payload FROM coordination_events WHERE event='lease_grant' AND agent_id=$1",
            &[&r],
        )
        .await;
    assert_eq!(events.len(), 1);
    let payload: Value = serde_json::from_str(events[0].get::<_, &str>(0)).unwrap();
    assert_eq!(payload["t3"]["origin"], json!(e), "{payload}");
    assert_eq!(payload["t3"]["thread"], json!(thread), "{payload}");
    let rings = f.rings(&r).await;
    assert_eq!(rings.len(), 1, "{rings:?}");
    assert_eq!(rings[0].0.as_deref(), Some("t3"));
    assert_eq!(rings[0].3.as_deref(), Some(e.as_str()));
    assert!(rings[0].4, "the grant's ring keeps its reserved slot");
    // The settle, the drain and the claim run in one call: the caller that
    // granted is handed the grant's ring at once, and a held claim is not
    // issued again.
    let claims = granted["host_claims"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        claims.iter().any(|c| c["agent_id"] == json!(r)),
        "the originator is handed the grant's ring: {granted}"
    );
    let again = f.call("agents", json!({}), &eh, "alice").await;
    assert!(
        again["host_claims"]
            .as_array()
            .is_none_or(|c| c.iter().all(|c| c["agent_id"] != json!(r))),
        "{again}"
    );
    storage
        .client()
        .execute(
            "DELETE FROM coordination_wakes WHERE recipient_agent_id='cap-filler'",
            &[],
        )
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_refused_claimant_keeps_the_listener_and_is_admitted_after_prune() {
    // §9 question 11 (a), condition 3.
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000005";
    let host = json!({"kind": "t3", "thread_id": thread, "env": ENV});
    let (b, bh) = f.register("bob", "holder", claude()).await;
    let holder = f
        .call(
            "attach",
            json!({"attachment_id": tag('8'), "host": host}),
            &bh,
            "bob",
        )
        .await;
    assert_eq!(holder["host"]["kind"], json!("t3"), "{holder}");
    f.call(
        "detach",
        json!({"attachment_id": tag('8'), "generation": holder["generation"]}),
        &bh,
        "bob",
    )
    .await;
    let (c, ch) = f.register("alice", "claimant", claude()).await;
    let refused = f
        .call(
            "attach",
            json!({"attachment_id": tag('9'), "host": host, "stand_down": true,
                   "executor": {"env": ENV}}),
            &ch,
            "alice",
        )
        .await;
    assert_eq!(
        refused["host"],
        json!({"kind": "t3", "refused": "duplicate_route"}),
        "{refused}"
    );
    // Its mail keeps today's listener path.
    let (_, sh) = executor(&f, "sender", '0').await;
    let sent = f
        .call(
            "send",
            json!({"to": c, "text": "q11 listener", "request_id": "q11-one", "urgent": true}),
            &sh,
            "alice",
        )
        .await;
    assert_ne!(sent["wake"]["route"], json!("t3"), "{sent}");
    assert!(sent.get("host_claims").is_none(), "{sent}");

    // Near-miss: while the holder is merely quiet, the claimant is still
    // refused.
    let again = f
        .call(
            "attach",
            json!({"attachment_id": tag('9'), "host": host, "stand_down": true,
                   "executor": {"env": ENV}}),
            &ch,
            "alice",
        )
        .await;
    assert_eq!(
        again["host"]["refused"],
        json!("duplicate_route"),
        "{again}"
    );

    // Once prune deletes the holder's row, the next attach is admitted.
    let storage = f.service.snapshot().storage.unwrap();
    let old = crate::board::store::now() - crate::board::lease::AGENT_RETENTION - 3600.0;
    storage
        .client()
        .execute(
            "UPDATE coordination_agents SET last_activity=$1,lease_until=NULL WHERE agent_id=$2",
            &[&old, &b],
        )
        .await
        .unwrap();
    f.board
        .with_store(|store, client| Box::pin(async move { store.prune(client, 30).await }))
        .await
        .unwrap();
    assert!(
        f.rows("SELECT 1 FROM coordination_agents WHERE agent_id=$1", &[&b])
            .await
            .is_empty(),
        "prune deleted the quiet holder"
    );
    let admitted = f
        .call(
            "attach",
            json!({"attachment_id": tag('9'), "host": host, "stand_down": true,
                   "executor": {"env": ENV}}),
            &ch,
            "alice",
        )
        .await;
    assert_eq!(admitted["host"]["kind"], json!("t3"), "{admitted}");
    assert!(admitted["host"].get("refused").is_none(), "{admitted}");
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_parked_waiter_keeps_its_ticket_for_the_resumable_retention_only() {
    // §4.6 as ruled (option b): the roster lists a parked released T3 row
    // past its recency window; the departure sweep and prune keep it for
    // the resumable retention and no longer.
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000006";
    let host = json!({"kind": "t3", "thread_id": thread, "env": ENV});
    let lease = "claim:t3-retention-test";
    let (r, rh, attached) = on_t3_path(&f, thread, 'b').await;
    let (_, hh) = f.register("alice", "holder", claude()).await;
    f.call("attach", json!({"attachment_id": tag('c')}), &hh, "alice")
        .await;
    f.call("lease", json!({"name": lease, "ttl": 600}), &hh, "alice")
        .await;
    f.call("lease", json!({"name": lease, "ttl": 600}), &rh, "alice")
        .await;
    // Near-miss: an unparked `resumable: false` waiter.
    let (e, eh) = f
        .register(
            "alice",
            "ephemeral",
            json!({"pull": true, "resumable": false}),
        )
        .await;
    f.call("attach", json!({"attachment_id": tag('d')}), &eh, "alice")
        .await;
    f.call("lease", json!({"name": lease, "ttl": 600}), &eh, "alice")
        .await;
    park_and_release(&f, &rh, &attached, 'b').await;

    let storage = f.service.snapshot().storage.unwrap();
    let age = |agent: String, secs: f64| {
        let storage = storage.clone();
        async move {
            let at = crate::board::store::now() - secs;
            storage
                .client()
                .execute(
                    "UPDATE coordination_agents SET last_activity=$1,lease_until=NULL \
                     WHERE agent_id=$2",
                    &[&at, &agent],
                )
                .await
                .unwrap();
        }
    };
    let fr = &f;
    let ticket = |agent: String| async move {
        !fr.rows(
            "SELECT 1 FROM coordination_lease_waiters WHERE name=$1 AND agent_id=$2",
            &[&lease, &agent],
        )
        .await
        .is_empty()
    };
    let exists = |agent: String| async move {
        !fr.rows(
            "SELECT 1 FROM coordination_agents WHERE agent_id=$1",
            &[&agent],
        )
        .await
        .is_empty()
    };
    let prune = || {
        f.board
            .with_store(|store, client| Box::pin(async move { store.prune(client, 30).await }))
    };

    // Two hours quiet: the release's sweep and prune take the ephemeral
    // waiter, and keep the parked T3 row, its ticket and its roster entry.
    age(r.clone(), 7200.0).await;
    age(e.clone(), 7200.0).await;
    f.call("release", json!({"name": lease}), &hh, "alice")
        .await;
    prune().await.unwrap();
    assert!(!ticket(e.clone()).await, "the ephemeral waiter is swept");
    assert!(!exists(e.clone()).await, "the ephemeral row is pruned");
    assert!(
        ticket(r.clone()).await,
        "the parked T3 waiter keeps its ticket"
    );
    assert!(exists(r.clone()).await);
    assert_eq!(f.listed(&rh, "alice", &r).await["agent_id"], json!(r));

    // A claimant of another principal is refused while the row stands.
    let (_, bh) = f.register("bob", "claimant", claude()).await;
    let refused = f
        .call(
            "attach",
            json!({"attachment_id": tag('e'), "host": host}),
            &bh,
            "bob",
        )
        .await;
    assert_eq!(
        refused["host"]["refused"],
        json!("duplicate_route"),
        "{refused}"
    );

    // Past the resumable retention with no mail naming it, a live park keeps
    // nothing: the row and its ticket go, and the claimant is admitted.
    age(r.clone(), crate::board::lease::AGENT_RETENTION + 3600.0).await;
    prune().await.unwrap();
    assert!(!exists(r.clone()).await, "the parked T3 row is pruned");
    assert!(!ticket(r.clone()).await);
    let admitted = f
        .call(
            "attach",
            json!({"attachment_id": tag('e'), "host": host}),
            &bh,
            "bob",
        )
        .await;
    assert_eq!(admitted["host"]["kind"], json!("t3"), "{admitted}");
    assert!(admitted["host"].get("refused").is_none(), "{admitted}");
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_claims_go_only_to_a_client_that_strips_them() {
    // §4.4 and §4.10: a declared executor's request without the header (a
    // CLI command, a hook helper, an older shim) or with a near-miss value
    // takes no claim, and the ring stays pending for a client that does.
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000007";
    let (r, rh, attached) = on_t3_path(&f, thread, 'a').await;
    park_and_release(&f, &rh, &attached, 'a').await;
    let (_, sh) = executor(&f, "sender", 'b').await;
    let mut bare = sh.clone();
    bare.remove(crate::board::dispatch::HOST_CLAIMS_HEADER);
    let sent = f.call("send", mail(&r, "strip-one"), &bare, "alice").await;
    assert!(sent.get("host_claims").is_none(), "{sent}");
    assert_eq!(f.rings(&r).await[0].1.as_deref(), Some("pending"));
    for near in ["1", "Strip", "strip ", "true"] {
        let mut h = bare.clone();
        h.insert(
            crate::board::dispatch::HOST_CLAIMS_HEADER.into(),
            near.into(),
        );
        let listed = f.call("agents", json!({}), &h, "alice").await;
        assert!(listed.get("host_claims").is_none(), "{near}: {listed}");
        let tool = f
            .board
            .dispatch_tool("agents", Map::new(), &h, "alice")
            .await
            .unwrap();
        assert!(tool.get("host_claims").is_none(), "{near}: {tool}");
    }
    assert_eq!(f.rings(&r).await[0].1.as_deref(), Some("pending"));
    // The exact value on the tool path takes it, naming the ring's message.
    let tool = f
        .board
        .dispatch_tool("agents", Map::new(), &sh, "alice")
        .await
        .unwrap();
    assert_eq!(claim_to(&tool, &r)["agent_id"], json!(r), "{tool}");
    assert_eq!(claim_to(&tool, &r)["message_id"], sent["message_id"]);
    assert_eq!(f.rings(&r).await[0].1.as_deref(), Some("claimed"));
}

/// Ruling q12 (§4.8): `wake.route` names the path only for a recipient with
/// `ring_mode = t3`. A recipient without it keeps today's receipt byte for
/// byte, so no decision carries `route` (near-miss each: `rung`, `hinted`,
/// `withheld`, `not_needed`, `capped`, `no_path`).
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_route_is_absent_from_every_receipt_to_a_row_without_t3_mode() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let storage = f.service.snapshot().storage.unwrap();
    let client = storage.client();
    let now = crate::board::store::now();
    let (_, sh) = f.register("alice", "sender", claude()).await;
    let park = |clear_by: &str| {
        json!({"park_reason": "waiting_peer", "park_needs": "a review",
               "park_clear_by": clear_by})
    };
    let mut cases = Vec::new();

    // hinted: an unparked row active just now.
    let (hinted, _) = f.register("alice", "hinted", claude()).await;
    cases.push((hinted, "hinted"));

    // not_needed: an unparked row idle past the active window.
    let (idle, _) = f.register("alice", "idle", claude()).await;
    client
        .execute(
            "UPDATE coordination_agents SET last_activity=$1 WHERE agent_id=$2",
            &[&(now - 7200.0), &idle],
        )
        .await
        .unwrap();
    cases.push((idle, "not_needed"));

    // withheld: parked for a clearer the sender is not.
    let (held, hh) = f.register("alice", "held", claude()).await;
    f.call("update", park(&tag('9')), &hh, "alice").await;
    cases.push((held, "withheld"));

    // no_path: parked for anyone, with no listener.
    let (lost, lh) = f.register("alice", "lost", claude()).await;
    f.call("update", park("anyone"), &lh, "alice").await;
    cases.push((lost, "no_path"));

    // rung: parked for anyone, attached with its wake enabled.
    let (rung, rh) = f.register("alice", "rung", claude()).await;
    f.call("attach", json!({"attachment_id": tag('8')}), &rh, "alice")
        .await;
    f.call("update", park("anyone"), &rh, "alice").await;
    client
        .execute(
            "UPDATE coordination_agents SET wake_enabled=true WHERE agent_id=$1",
            &[&rung],
        )
        .await
        .unwrap();
    cases.push((rung, "rung"));

    // capped: parked for anyone, with this hour's rings used up.
    let (full, fh) = f.register("alice", "full", claude()).await;
    f.call("update", park("anyone"), &fh, "alice").await;
    let cap = f.service.config.coordination.wake.per_recipient_per_hour;
    for i in 0..cap {
        client
            .execute(
                "INSERT INTO coordination_wakes (recipient_agent_id,sender_agent_id,message_id,\
                 decision,reason,ring_at,created_at) VALUES ($1,'cap-filler',$2,'rung','anyone',\
                 $3,$3)",
                &[&full, &format!("route-cap-{i}"), &now],
            )
            .await
            .unwrap();
    }
    cases.push((full, "capped"));

    for (i, (agent, decision)) in cases.iter().enumerate() {
        assert_ne!(f.column(agent, "ring_mode").await, json!("t3"));
        let sent = f
            .call("send", mail(agent, &format!("route-{i}")), &sh, "alice")
            .await;
        let wake = sent["wake"].as_object().unwrap();
        assert_eq!(wake["decision"], json!(decision), "{sent}");
        assert!(!wake.contains_key("route"), "{decision}: {sent}");
        if let Some(receipt) = wake.get("receipt") {
            assert!(receipt.get("route").is_none(), "{decision}: {sent}");
        }
    }
}

/// Test 24a through dispatch: a park on a row with `ring_mode = t3` returns
/// §4.8a's phase 2a line; the same row parked in its first turn, after the
/// offer but before the binding activates the mode, keeps the phase 1 line
/// (near-miss), and so does a row whose mode was withdrawn (near-miss).
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_park_result_says_the_board_rings_only_once_the_mode_is_on() {
    use crate::board::store::{PARK_T3_CLAUDE, PARK_T3_RINGS};
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (r, rh) = f.register("alice", "recipient", claude()).await;
    let thread = "mcp:00000000-0000-4000-8000-000000000024";
    let host = json!({"kind": "t3", "thread_id": thread, "env": ENV});
    let attached = f
        .call(
            "attach",
            json!({"attachment_id": tag('a'), "host": host, "stand_down": true,
                   "executor": {"env": ENV}, "turn": 1,
                   "turn_end": {"turn": 1, "attachment": tag('a')}}),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(
        attached["ring_offer"],
        json!({"generation": 1}),
        "{attached}"
    );
    let park = json!({"park_reason": "waiting_peer", "park_needs": "a review",
                      "park_clear_by": "anyone"});
    let before = f.call("update", park.clone(), &rh, "alice").await;
    assert_eq!(before["warning"], json!(PARK_T3_CLAUDE), "{before}");

    let on = f
        .call(
            "heartbeat",
            beat(&attached, 'a', json!({"binding": 1})),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(on["ring_via"], json!("t3"), "{on}");
    assert_eq!(f.column(&r, "ring_mode").await, json!("t3"));
    let on_path = f.call("update", park.clone(), &rh, "alice").await;
    assert_eq!(on_path["warning"], json!(PARK_T3_RINGS), "{on_path}");

    // `stand_down: false` on a heartbeat withdraws the mode (§4.1) and keeps
    // the route: the phase 1 line again.
    f.call(
        "heartbeat",
        beat(&attached, 'a', json!({"stand_down": false})),
        &rh,
        "alice",
    )
    .await;
    assert_ne!(f.column(&r, "ring_mode").await, json!("t3"));
    let withdrawn = f.call("update", park, &rh, "alice").await;
    assert_eq!(withdrawn["warning"], json!(PARK_T3_CLAUDE), "{withdrawn}");
}

impl Fixture {
    /// The Stop hook's `park_gate` for `agent` of `alice`, with the tag the
    /// hook would send for `turn` under `attachment`'s `generation`.
    async fn gate(
        &self,
        agent: &str,
        attachment: char,
        turn: Option<i64>,
        generation: Option<i64>,
        since: Option<f64>,
    ) -> Value {
        let agent = agent.to_string();
        let tag = crate::board::t3_ring::GateTag {
            turn,
            attachment: Some(tag(attachment)),
            generation,
        };
        self.board
            .with_store(move |store, client| {
                Box::pin(async move { store.park_gate(client, &agent, "alice", since, &tag).await })
            })
            .await
            .unwrap()
    }

    /// `(host_state, claim_token, retry_at, fence_turn, fence_generation)`
    /// of the newest ring to `agent`.
    async fn newest_ring(
        &self,
        agent: &str,
    ) -> (
        Option<String>,
        Option<String>,
        Option<f64>,
        Option<i64>,
        Option<i64>,
    ) {
        let rows = self
            .rows(
                "SELECT host_state,claim_token,retry_at,fence_turn,fence_generation \
                 FROM coordination_wakes WHERE recipient_agent_id=$1 \
                 ORDER BY wake_id DESC LIMIT 1",
                &[&agent],
            )
            .await;
        let r = &rows[0];
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    }
}

/// Test 19 through the store: the Stop gate for a stood-down row blocks
/// once for its unread T3 mail and takes the rings it blocks for, so the
/// claimant's fence is refused and no claim is offered for 60 s (one turn,
/// not two); after the send it applies the after-the-send rule; a T3 ring
/// alone never trips `rung_since_park` (near-miss: a listener ring does);
/// one block carries both asks. With tests 22 and 24: plain mail to an
/// unparked T3 row creates no ring and urgent mail to an active one is
/// `hinted`, as for any row.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_stop_gate_blocks_once_and_takes_the_rings_it_blocks_for() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000019";
    let (r, rh, attached) = on_t3_path(&f, thread, 'c').await;
    park_and_release(&f, &rh, &attached, 'c').await;
    let (_, sh) = executor(&f, "sender", '1').await;

    // A claimed ring: the gate blocks, returns it to pending with its token
    // cleared and a holdoff of at least 60 s, and the claimant's fence is
    // then refused.
    let sent = f.call("send", mail(&r, "gate-one"), &sh, "alice").await;
    let claim = claim_to(&sent, &r);
    assert_eq!(f.newest_ring(&r).await.0.as_deref(), Some("claimed"));
    let before = crate::board::store::now();
    let blocked = f.gate(&r, 'c', Some(1), None, None).await;
    assert_eq!(blocked, json!({"gate": "block", "reason": "t3_mail"}));
    let (state, token, retry_at, _, _) = f.newest_ring(&r).await;
    assert_eq!(state.as_deref(), Some("pending"));
    assert_eq!(token, None);
    assert!(retry_at.unwrap() >= before + 60.0, "{retry_at:?}");
    let fence = json!({"wake_id": claim["wake_id"], "token": claim["token"],
                       "state": "spawning"});
    assert_eq!(
        f.refused("host_report", fence, &sh, "alice").await,
        "host_report_refused"
    );
    // No claim is offered inside the holdoff.
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    assert!(claim_to(&listed, &r).is_null(), "{listed}");

    // Past the holdoff the ring is offered again and sent.
    f.rows(
        "UPDATE coordination_wakes SET retry_at=$1 WHERE recipient_agent_id=$2",
        &[&(crate::board::store::now() - 1.0), &r],
    )
    .await;
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    let claim = claim_to(&listed, &r);
    assert_eq!(claim["agent_id"], json!(r), "{listed}");
    let report =
        |state: &str| json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": state});
    let fence = f
        .call("host_report", report("spawning"), &sh, "alice")
        .await;
    assert_eq!(fence["launch"], json!(true), "{fence}");
    f.call("host_report", report("sent"), &sh, "alice").await;
    let (state, _, _, fence_turn, fence_gen) = f.newest_ring(&r).await;
    assert_eq!(state.as_deref(), Some("sent"));
    let (fence_turn, fence_gen) = (fence_turn.unwrap(), fence_gen.unwrap_or(0));

    // After the send: the turn open at the fence, and a later turn of the
    // same detached generation, are not after it (near-miss); a later turn
    // under a later generation is, and blocks.
    let since = crate::board::store::now() - 3600.0;
    for (turn, generation) in [(fence_turn, fence_gen), (fence_turn + 1, fence_gen)] {
        let open = f
            .gate(&r, 'c', Some(turn), Some(generation), Some(since))
            .await;
        // Parked, and its only rung mail is a T3 ring: not `rung_since_park`.
        assert_eq!(
            open,
            json!({"gate": "allow", "reason": "parked"}),
            "{turn}/{generation}"
        );
    }
    let after = f
        .gate(&r, 'c', Some(fence_turn + 1), Some(fence_gen + 1), None)
        .await;
    assert_eq!(after, json!({"gate": "block", "reason": "t3_mail"}));

    // Near-miss: a listener ring since the park still trips the park ask.
    let (l, lh) = f.register("alice", "listener", claude()).await;
    f.call("attach", json!({"attachment_id": tag('2')}), &lh, "alice")
        .await;
    f.call(
        "update",
        json!({"park_reason": "waiting_peer", "park_needs": "a review",
               "park_clear_by": "anyone"}),
        &lh,
        "alice",
    )
    .await;
    f.rows(
        "UPDATE coordination_agents SET wake_enabled=true WHERE agent_id=$1",
        &[&l],
    )
    .await;
    let rung = f
        .call("send", mail(&l, "gate-listener"), &sh, "alice")
        .await;
    assert_eq!(rung["wake"]["decision"], json!("rung"), "{rung}");
    let listener_gate = f
        .board
        .with_store({
            let l = l.clone();
            move |store, client| {
                let tag = crate::board::t3_ring::GateTag {
                    turn: None,
                    attachment: None,
                    generation: None,
                };
                Box::pin(async move {
                    store
                        .park_gate(client, &l, "alice", Some(since), &tag)
                        .await
                })
            }
        })
        .await
        .unwrap();
    assert_eq!(
        listener_gate,
        json!({"gate": "block", "reason": "rung_since_park"})
    );

    // Tests 22 and 24 on an unparked T3 row: urgent mail while it is active
    // is `hinted`, plain mail rings nothing, and urgent mail once it is
    // idle makes one T3 ring; then one block carries both asks.
    let (u, uh, _) = on_t3_path(&f, "mcp:00000000-0000-4000-8000-000000000022", 'd').await;
    let hinted = f
        .call(
            "send",
            json!({"to": u, "text": "t3 urgent", "request_id": "gate-urgent-active",
                   "urgent": true}),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(hinted["wake"]["decision"], json!("hinted"), "{hinted}");
    f.rows(
        "UPDATE coordination_agents SET last_activity=$1 WHERE agent_id=$2",
        &[&(crate::board::store::now() - 7200.0), &u],
    )
    .await;
    let plain = f.call("send", mail(&u, "gate-plain"), &sh, "alice").await;
    assert_eq!(plain["wake"]["decision"], json!("not_needed"), "{plain}");
    assert!(f.rings(&u).await.is_empty());
    let urgent = f
        .call(
            "send",
            json!({"to": u, "text": "t3 urgent", "request_id": "gate-urgent-idle",
                   "urgent": true}),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(urgent["wake"]["route"], json!("t3"), "{urgent}");
    assert_eq!(f.rings(&u).await.len(), 1);
    let both = f
        .gate(
            &u,
            'd',
            Some(1),
            None,
            Some(crate::board::store::now() - 1.0),
        )
        .await;
    assert_eq!(both, json!({"gate": "block", "reason": "t3_mail_and_park"}));
    let _ = uh;
}

/// Test 10 and test 8 through dispatch: an originator whose claim fails its
/// own check is suspended until it attaches again, no other session may
/// carry its ring meanwhile, and the recipient's mode is untouched; a `rejected`
/// send then withdraws the mode, and the ring held behind it moves to the
/// listener with no claim token.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_originator_fault_suspends_only_it_and_a_rejected_send_withdraws_the_mode() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000010";
    let (r, rh, attached) = on_t3_path(&f, thread, '8').await;
    park_and_release(&f, &rh, &attached, '8').await;
    let (s, sh) = executor(&f, "origin", '3').await;
    let (_, sh2) = executor(&f, "other", '4').await;
    let report = |claim: &Value, state: &str, extra: Value| {
        let mut p = json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": state});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };

    let sent = f.call("send", mail(&r, "fault-one"), &sh, "alice").await;
    let claim = claim_to(&sent, &r);
    f.call(
        "host_report",
        report(&claim, "not_started", json!({"error": "no_binding"})),
        &sh,
        "alice",
    )
    .await;
    assert_eq!(f.column(&s, "executor_suspended").await, json!(true));
    assert_eq!(f.column(&r, "ring_mode").await, json!("t3"));
    // Suspended, the originator is offered nothing, and no other session
    // may carry its ring (near-miss: only the originator or the recipient's
    // own shim can, §4.3).
    // Other tests share the bank, and any owner executor's settle may
    // originate another test's lease grant (§4.6), so only claims on this
    // test's recipient count.
    let none_for = |reply: &Value| {
        reply["host_claims"]
            .as_array()
            .is_none_or(|c| c.iter().all(|c| c["agent_id"] != json!(r)))
    };
    let mine = f.call("agents", json!({}), &sh, "alice").await;
    assert!(none_for(&mine), "{mine}");
    let theirs = f.call("agents", json!({}), &sh2, "alice").await;
    assert!(none_for(&theirs), "{theirs}");
    // Attaching again clears the suspension, and the ring is offered to it
    // again.
    f.call(
        "attach",
        json!({"attachment_id": tag('3'), "executor": {"env": ENV}}),
        &sh,
        "alice",
    )
    .await;
    assert_eq!(f.column(&s, "executor_suspended").await, json!(false));
    let mine = f.call("agents", json!({}), &sh, "alice").await;
    let again = mine["host_claims"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["agent_id"] == json!(r)))
        .cloned()
        .unwrap_or_default();
    assert_eq!(again["wake_id"], claim["wake_id"], "{mine}");

    // The originator's send is rejected while another ring is held
    // behind it: the mode is withdrawn and the held ring moves to the
    // listener, its token cleared.
    let fence = f
        .call(
            "host_report",
            report(&again, "spawning", json!({})),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(fence["launch"], json!(true), "{fence}");
    let held = f.call("send", mail(&r, "fault-two"), &sh, "alice").await;
    assert_eq!(held["wake"]["reason"], json!("held"), "{held}");
    let rejected = f
        .call(
            "host_report",
            report(&again, "rejected", json!({"error": "thread_not_found"})),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(
        rejected["receipt"]["reason"],
        json!("host_route_stale"),
        "{rejected}"
    );
    assert_eq!(f.column(&r, "ring_mode").await, json!("listener"));
    let rings = f.rings(&r).await;
    assert_eq!(rings.len(), 2, "{rings:?}");
    assert_eq!(rings[0].1.as_deref(), Some("rejected"));
    assert_eq!(rings[1].0.as_deref(), Some("listener"), "{rings:?}");
    assert_eq!(rings[1].2, None);
    // The spent claim's token is kept nowhere once the ring is terminal.
    assert_eq!(rings[0].2, None, "{rings:?}");
    // The moved ring's receipt is the listener's, and its sender, of the
    // recipient's own principal, gets the owner view the send's decision
    // would give it: the route's ids and the fallback that names them.
    let replay = f.call("send", mail(&r, "fault-two"), &sh, "alice").await;
    let receipt = &replay["wake"];
    assert_eq!(receipt["route"], json!("listener"), "{replay}");
    assert_eq!(receipt["host_thread_id"], json!(thread), "{replay}");
    assert_eq!(receipt["host_env"], json!(ENV), "{replay}");
}

/// Test 10: an originator's fence is refused without a fault when the
/// recipient attached after the claim, and the ring goes to the recipient's
/// own shim.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_originator_fence_yields_to_a_recipient_that_attached_after_the_claim() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000011";
    let (r, rh, attached) = on_t3_path(&f, thread, '2').await;
    park_and_release(&f, &rh, &attached, '2').await;
    let (s, sh) = executor(&f, "origin", '5').await;
    let sent = f.call("send", mail(&r, "yield-one"), &sh, "alice").await;
    let claim = claim_to(&sent, &r);
    assert_eq!(claim["agent_id"], json!(r), "{sent}");

    // The recipient's own session comes back and keeps the T3 path.
    let host = json!({"kind": "t3", "thread_id": thread, "env": ENV});
    let back = f
        .call(
            "attach",
            json!({"attachment_id": tag('3'), "host": host, "stand_down": true,
                   "executor": {"env": ENV}, "binding": 1, "turn": 1,
                   "turn_end": {"turn": 1, "attachment": tag('3')}}),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(back["ring_via"], json!("t3"), "{back}");

    let fence = f
        .call(
            "host_report",
            json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": "spawning"}),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(fence["launch"], json!(false), "{fence}");
    assert_eq!(fence["outcome"], json!("recipient_attached"), "{fence}");
    assert_eq!(f.column(&s, "executor_suspended").await, json!(false));
    let rings = f.rings(&r).await;
    assert_eq!(rings[0].1.as_deref(), Some("pending"), "{rings:?}");
    assert_eq!(rings[0].2, None);
}

impl Fixture {
    /// `(host_state, retry_at)` of each ring to `agent`, oldest first.
    async fn ring_states(&self, agent: &str) -> Vec<(Option<String>, Option<f64>)> {
        self.rows(
            "SELECT host_state,retry_at FROM coordination_wakes WHERE recipient_agent_id=$1              ORDER BY wake_id",
            &[&agent],
        )
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
    }
}

/// Continuation ordering (§4.5 "The Stop gate", test 18's interleavings):
/// the fence commits before the gate. The turn open at the fence is not
/// blocked and takes nothing (near-miss); a later turn's block holds every
/// pre-fence ring off for 60 s, so the ring held behind the send is not
/// claimed while the continuation reads, and the spawning ring is left to
/// its own report.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_a_fence_before_the_gate_keeps_held_rings_off_during_the_continuation() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000018";
    let (r, rh, attached) = on_t3_path(&f, thread, '4').await;
    park_and_release(&f, &rh, &attached, '4').await;
    let (s, sh) = executor(&f, "sender", '6').await;
    let sent = f.call("send", mail(&r, "order-one"), &sh, "alice").await;
    let claim = claim_to(&sent, &r);
    let report =
        |state: &str| json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": state});
    let fence = f
        .call("host_report", report("spawning"), &sh, "alice")
        .await;
    assert_eq!(fence["launch"], json!(true), "{fence}");
    let held = f.call("send", mail(&r, "order-two"), &sh, "alice").await;
    assert_eq!(held["wake"]["reason"], json!("held"), "{held}");
    let rows = f
        .rows(
            "SELECT fence_turn,fence_generation FROM coordination_wakes \
             WHERE wake_id=$1",
            &[&claim["wake_id"].as_i64().unwrap()],
        )
        .await;
    let fence_turn: i64 = rows[0].get::<_, Option<i64>>(0).unwrap();
    let fence_gen: i64 = rows[0].get::<_, Option<i64>>(1).unwrap_or(0);
    // The turn open at the fence: allowed, and nothing is taken.
    let open = f
        .gate(&r, '4', Some(fence_turn), Some(fence_gen), None)
        .await;
    assert_eq!(open, json!({"gate": "allow", "reason": "parked"}));
    let before = f.ring_states(&r).await;
    assert_eq!(before[0].0.as_deref(), Some("spawning"));
    assert_eq!(before[1].1, None, "{before:?}");

    // A later turn under a later generation: blocked; the held ring is held
    // off for 60 s and the spawning ring is untouched.
    let now = crate::board::store::now();
    let blocked = f
        .gate(&r, '4', Some(fence_turn + 1), Some(fence_gen + 1), None)
        .await;
    assert_eq!(blocked, json!({"gate": "block", "reason": "t3_mail"}));
    let after = f.ring_states(&r).await;
    assert_eq!(after[0], before[0], "{after:?}");
    assert!(after[1].1.unwrap() >= now + 60.0, "{after:?}");

    // The send ends `not_started` with no T3 server running, which is not a
    // fault, so the sender stays a carrier; the held ring is still not
    // offered inside the holdoff, though its cover ended without a reading
    // turn.
    let mut ended = report("not_started");
    ended["error"] = json!("no_server");
    f.call("host_report", ended, &sh, "alice").await;
    assert_eq!(f.column(&s, "executor_suspended").await, json!(false));
    let held_id: i64 = f
        .rows(
            "SELECT max(wake_id) FROM coordination_wakes WHERE recipient_agent_id=$1",
            &[&r],
        )
        .await[0]
        .get(0);
    // Its `ring_at` is moved past the sender's 30 s fan-out stagger, so only
    // the holdoff can keep it off.
    f.rows(
        "UPDATE coordination_wakes SET ring_at=$1 WHERE wake_id=$2",
        &[&(crate::board::store::now() - 1.0), &held_id],
    )
    .await;
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    let offered: Vec<i64> = listed["host_claims"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter(|c| c["agent_id"] == json!(r))
                .filter_map(|c| c["wake_id"].as_i64())
                .collect()
        })
        .unwrap_or_default();
    assert!(!offered.contains(&held_id), "{listed}");
    // Past the holdoff it is offered.
    f.rows(
        "UPDATE coordination_wakes SET retry_at=$1 WHERE wake_id=$2",
        &[&(crate::board::store::now() - 1.0), &held_id],
    )
    .await;
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    assert_eq!(claim_to(&listed, &r)["wake_id"], json!(held_id), "{listed}");
}

impl Fixture {
    /// Move a claim's `claim_until` to `by` seconds from now.
    async fn shift_claim(&self, claim: &Value, by: f64) {
        self.rows(
            "UPDATE coordination_wakes SET claim_until=$1 WHERE wake_id=$2",
            &[
                &(crate::board::store::now() + by),
                &claim["wake_id"].as_i64().unwrap(),
            ],
        )
        .await;
    }
}

/// Test 13 and test 20 at the fence: a claim fenced inside its 20 s window
/// launches and one fenced after it is answered with no launch (near-miss
/// pair, by moving `claim_until`); a fence that finds the thread's hourly cap spent ends
/// `capped` without a launch; a fence after the recipient acknowledged the
/// mail ends `satisfied` without a launch; a `sent` report after its
/// `spawning` ring lapsed to `unknown` changes nothing.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_the_fence_honours_the_claim_window_the_cap_and_an_acknowledgement() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let fence = |claim: &Value| json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": "spawning"});
    let (_, sh) = executor(&f, "sender-inside", '7').await;
    // The window: 19 s into it (1 s left) launches; past it is refused.
    let (inside, ih, ia) = on_t3_path(&f, "mcp:00000000-0000-4000-8000-000000000131", 'a').await;
    park_and_release(&f, &ih, &ia, 'a').await;
    let sent = f
        .call("send", mail(&inside, "window-in"), &sh, "alice")
        .await;
    let claim = claim_to(&sent, &inside);
    f.shift_claim(&claim, 1.0).await;
    let ok = f.call("host_report", fence(&claim), &sh, "alice").await;
    assert_eq!(ok["launch"], json!(true), "{ok}");

    let (_, sh) = executor(&f, "sender-late", '8').await;
    let (late, lh, la) = on_t3_path(&f, "mcp:00000000-0000-4000-8000-000000000132", 'b').await;
    park_and_release(&f, &lh, &la, 'b').await;
    let sent = f
        .call("send", mail(&late, "window-out"), &sh, "alice")
        .await;
    let claim = claim_to(&sent, &late);
    f.shift_claim(&claim, -1.0).await;
    // The lapsed claim's fence is answered, not an error: no launch, and the
    // ring is back to pending with its token cleared.
    let lapsed = f.call("host_report", fence(&claim), &sh, "alice").await;
    assert_eq!(lapsed["launch"], json!(false), "{lapsed}");
    assert_eq!(lapsed["outcome"], json!("claim_lapsed"), "{lapsed}");
    let rings = f.rings(&late).await;
    assert_eq!(rings[0].1.as_deref(), Some("pending"), "{rings:?}");
    assert_eq!(rings[0].2, None);

    let (_, sh) = executor(&f, "sender-cap", '9').await;
    // The cap: twelve charged sends to this thread within the hour.
    let thread = "mcp:00000000-0000-4000-8000-000000000133";
    let (full, fh, fa) = on_t3_path(&f, thread, 'c').await;
    park_and_release(&f, &fh, &fa, 'c').await;
    let sent = f.call("send", mail(&full, "cap"), &sh, "alice").await;
    let claim = claim_to(&sent, &full);
    let now = crate::board::store::now();
    for i in 0..12 {
        f.rows(
            "INSERT INTO coordination_wakes (recipient_agent_id,sender_agent_id,message_id,\
             decision,reason,ring_at,created_at,route,host_state,cap_charged,cap_env,\
             cap_thread,spawned_at) VALUES ('cap-filler','cap-filler',$1,'rung','mail',\
             $2,$2,'t3','sent',true,$3,$4,$2)",
            &[&format!("fence-cap-{i}"), &now, &ENV, &thread],
        )
        .await;
    }
    let capped = f.call("host_report", fence(&claim), &sh, "alice").await;
    assert_eq!(capped["launch"], json!(false), "{capped}");
    assert_eq!(capped["state"], json!("capped"), "{capped}");
    assert_eq!(capped["receipt"]["reason"], json!("host_cap"), "{capped}");

    let (_, sh) = executor(&f, "sender-acked", '0').await;
    // Acknowledged before the fence: satisfied, nothing launched.
    let (read, rh, ra) = on_t3_path(&f, "mcp:00000000-0000-4000-8000-000000000134", 'd').await;
    park_and_release(&f, &rh, &ra, 'd').await;
    let sent = f.call("send", mail(&read, "acked"), &sh, "alice").await;
    let claim = claim_to(&sent, &read);
    f.call(
        "ack",
        json!({"message_id": sent["message_id"]}),
        &rh,
        "alice",
    )
    .await;
    let satisfied = f.call("host_report", fence(&claim), &sh, "alice").await;
    assert_eq!(satisfied["launch"], json!(false), "{satisfied}");
    assert_eq!(satisfied["outcome"], json!("satisfied"), "{satisfied}");
    assert_eq!(
        satisfied["receipt"]["reason"],
        json!("host_satisfied"),
        "{satisfied}"
    );

    // A late report cannot overwrite a newer state: a `spawning` ring whose
    // window passed is `unknown` when read, and the CLI's `sent` arriving
    // after that changes nothing (the notice is never sent twice).
    let (_, sh) = executor(&f, "sender-stale", 'e').await;
    let (stale, th, ta) = on_t3_path(&f, "mcp:00000000-0000-4000-8000-000000000135", 'f').await;
    park_and_release(&f, &th, &ta, 'f').await;
    let sent = f.call("send", mail(&stale, "stale"), &sh, "alice").await;
    let claim = claim_to(&sent, &stale);
    let ok = f.call("host_report", fence(&claim), &sh, "alice").await;
    assert_eq!(ok["launch"], json!(true), "{ok}");
    f.shift_claim(&claim, -1.0).await;
    let late = f
        .call(
            "host_report",
            json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": "sent",
                   "run_id": "run-late"}),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(late["outcome"], json!("claim_lapsed"), "{late}");
    assert_eq!(late["state"], json!("unknown"), "{late}");
    assert_eq!(
        late["receipt"]["reason"],
        json!("host_unconfirmed"),
        "{late}"
    );
    assert_eq!(f.rings(&stale).await[0].1.as_deref(), Some("unknown"));
}

impl Fixture {
    /// Insert `n` charged spawns on `thread` in this hour, for `filler`.
    async fn fill_cap(&self, filler: &str, thread: &str, n: usize) {
        let now = crate::board::store::now();
        for i in 0..n {
            self.rows(
                "INSERT INTO coordination_wakes (recipient_agent_id,sender_agent_id,message_id,\
                 decision,reason,ring_at,created_at,route,host_state,cap_charged,cap_env,\
                 cap_thread,spawned_at) VALUES ($1,$1,$2,'rung','mail',\
                 $3,$3,'t3','sent',true,$4,$5,$3)",
                &[&filler, &format!("{filler}-{i}"), &now, &ENV, &thread],
            )
            .await;
        }
    }

    async fn grants(&self, agent: &str) -> usize {
        self.rows(
            "SELECT 1 FROM coordination_events WHERE event='lease_grant' AND agent_id=$1",
            &[&agent],
        )
        .await
        .len()
    }

    /// End the current holds on `names` now, as if their TTLs ran out.
    async fn lapse_holds(&self, names: &[&str]) {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        self.rows(
            "UPDATE coordination_leases SET expires_at=$1 WHERE name = ANY($2)",
            &[&(crate::board::store::now() - 1.0), &names],
        )
        .await;
    }
}

/// §4.6 under one transaction: two leases settled together for the same T3
/// waiter with one cap slot left reserve it once, the other passing the
/// waiter over (it keeps its ticket); and a settle with no caller (the
/// `leases` listing; prune takes the same carrier) still knows the owners,
/// so an attached T3 waiter whose own shim can carry its grant is granted.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_one_settle_reserves_the_last_slot_once_and_a_callerless_settle_grants_an_attached_waiter()
 {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000136";
    let two = ["claim:t3-settle-two-a", "claim:t3-settle-two-b"];
    let (r, rh, attached) = on_t3_path(&f, thread, 'a').await;
    let (_, hh) = f.register("alice", "holder-two", claude()).await;
    f.call("attach", json!({"attachment_id": tag('b')}), &hh, "alice")
        .await;
    for lease in two {
        let held = f
            .call("lease", json!({"name": lease, "ttl": 600}), &hh, "alice")
            .await;
        assert_eq!(held["state"], json!("held"), "{held}");
        let queued = f
            .call("lease", json!({"name": lease, "ttl": 600}), &rh, "alice")
            .await;
        assert_ne!(queued["position"], Value::Null, "{queued}");
    }
    park_and_release(&f, &rh, &attached, 'a').await;
    f.fill_cap("cap-filler-two", thread, 11).await;
    f.lapse_holds(&two).await;
    let (_, eh) = executor(&f, "carrier-two", 'c').await;
    f.call("agents", json!({}), &eh, "alice").await;
    assert_eq!(f.grants(&r).await, 1, "two grants shared the last slot");
    let waiting = f
        .rows(
            "SELECT name FROM coordination_lease_waiters WHERE agent_id=$1",
            &[&r],
        )
        .await;
    assert_eq!(waiting.len(), 1, "the second lease keeps its ticket");

    // A listing's settle, with no caller: the attached waiter's own shim
    // carries the grant (near-miss: no owners would pass it over).
    let thread2 = "mcp:00000000-0000-4000-8000-000000000137";
    let listing = "claim:t3-settle-listing";
    let (r2, r2h, _) = on_t3_path(&f, thread2, 'd').await;
    let held = f
        .call("lease", json!({"name": listing, "ttl": 600}), &hh, "alice")
        .await;
    assert_eq!(held["state"], json!("held"), "{held}");
    f.call("lease", json!({"name": listing, "ttl": 600}), &r2h, "alice")
        .await;
    f.lapse_holds(&[listing]).await;
    f.call("leases", json!({}), &hh, "alice").await;
    assert_eq!(
        f.grants(&r2).await,
        1,
        "the attached T3 waiter was passed over"
    );
    f.rows(
        "DELETE FROM coordination_wakes WHERE recipient_agent_id='cap-filler-two'",
        &[],
    )
    .await;
    // The selection runs every test on one bank: drop the ticket the second
    // lease kept, so no later test's settle grants it to another executor.
    f.rows(
        "DELETE FROM coordination_lease_waiters WHERE agent_id=$1",
        &[&r],
    )
    .await;
}

impl Fixture {
    /// What `pseudolife-mcp coordination-recovery recover` writes on `rows`
    /// (its statement, narrowed because the tests of a selection share a
    /// bank).
    async fn recover(&self, rows: &[&str]) {
        let ids: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        self.rows(
            "UPDATE coordination_agents SET credential_hash=NULL,wake_enabled=FALSE,\
             attachment_id=NULL,lease_until=NULL,generation=generation+1,\
             lifecycle='revoked' WHERE agent_id=ANY($1)",
            &[&ids],
        )
        .await;
    }

    /// What `coordination-recovery rebind` writes on one row. It issues a
    /// fresh credential; this one hashes the row's own again.
    async fn rebind(&self, row: &str, h: &Headers) {
        let hash = crate::board::canon::hash_text(&h["x-pl-agent-key"]);
        self.rows(
            "UPDATE coordination_agents SET credential_hash=$1,lifecycle='registered' \
             WHERE agent_id=$2 AND credential_hash IS NULL",
            &[&hash, &row],
        )
        .await;
    }

    /// Makes every ring to `rows` due: the second ring of one sender waits
    /// out the fan-out stagger, and a ring that is not due proves nothing
    /// when it is not offered.
    async fn due(&self, rows: &[&str]) {
        let ids: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        self.rows(
            "UPDATE coordination_wakes SET ring_at=created_at WHERE recipient_agent_id=ANY($1)",
            &[&ids],
        )
        .await;
    }
}

/// #2576: a ring that a restored backup still holds starts no turn for a
/// recipient until its own session attaches again, whether or not the
/// operator has rebound it. The sender is rebound and attached all along, and
/// carries the ring of a recipient the restore left alone (near-miss, the
/// same reply). Once the recipient has attached and left, the sender is
/// handed the ring again: nothing was lost.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_a_restored_ring_waits_for_the_recipient_s_own_session() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000141";
    let (r, rh, ra) = on_t3_path(&f, thread, '4').await;
    let (kept, kh, ka) = on_t3_path(&f, "mcp:00000000-0000-4000-8000-000000000142", '5').await;
    park_and_release(&f, &rh, &ra, '4').await;
    park_and_release(&f, &kh, &ka, '5').await;
    let (s, sh) = executor(&f, "restored-sender", '6').await;
    // Without the strip header a send takes no claim: both rings are pending.
    let mut plain = sh.clone();
    plain.remove(crate::board::dispatch::HOST_CLAIMS_HEADER);
    let sent = f.call("send", mail(&r, "restored"), &plain, "alice").await;
    f.call("send", mail(&kept, "not-restored"), &plain, "alice")
        .await;
    assert_eq!(sent["wake"]["decision"], json!("pending"), "{sent}");
    f.due(&[&r, &kept]).await;

    // The restore: both sides revoked, only the sender rebound, and its
    // session attached again.
    f.recover(&[&r, &s]).await;
    f.rebind(&s, &sh).await;
    f.call(
        "attach",
        json!({"attachment_id": tag('7'), "executor": {"env": ENV}}),
        &sh,
        "alice",
    )
    .await;
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    assert_ne!(claim_to(&listed, &kept), Value::Null, "{listed}");
    assert_eq!(claim_to(&listed, &r), Value::Null, "{listed}");
    let replay = f.call("send", mail(&r, "restored"), &plain, "alice").await;
    assert_eq!(replay["wake"]["reason"], json!("host_unattended"));
    assert!(replay["wake"].get("host_thread_id").is_none(), "{replay}");

    // Rebound, its own adapter not started yet: old mail and new wait.
    f.rebind(&r, &rh).await;
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    assert_eq!(claim_to(&listed, &r), Value::Null, "{listed}");
    let fresh = f.call("send", mail(&r, "rebound"), &sh, "alice").await;
    assert_eq!(claim_to(&fresh, &r), Value::Null, "{fresh}");
    assert_eq!(fresh["wake"]["reason"], json!("host_unattended"), "{fresh}");
    f.due(&[&r]).await;
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    assert_eq!(claim_to(&listed, &r), Value::Null, "{listed}");
    let states: Vec<_> = f.rings(&r).await.into_iter().map(|x| (x.0, x.1)).collect();
    let pending = (Some("t3".to_string()), Some("pending".to_string()));
    assert_eq!(
        states,
        vec![pending.clone(), pending],
        "no ring was dropped"
    );

    // Its own session attaches, keeps the T3 path and is released.
    let back = f
        .call(
            "attach",
            json!({"attachment_id": tag('8'),
                   "host": {"kind": "t3", "thread_id": thread, "env": ENV},
                   "stand_down": true, "executor": {"env": ENV}, "binding": 1, "turn": 1,
                   "turn_end": {"turn": 1, "attachment": tag('8')}}),
            &rh,
            "alice",
        )
        .await;
    assert_eq!(back["ring_via"], json!("t3"), "{back}");
    assert_eq!(back["pending_count"], json!(2), "{back}");
    f.call(
        "detach",
        json!({"attachment_id": tag('8'), "generation": back["generation"]}),
        &rh,
        "alice",
    )
    .await;
    let listed = f.call("agents", json!({}), &sh, "alice").await;
    assert_ne!(claim_to(&listed, &r), Value::Null, "{listed}");
}

/// #2576 at the fence: a claim taken before the recipient was revoked does
/// not launch. `recover` runs with the daemon stopped, so in practice the
/// claim has lapsed by then; the test revokes the row under a live claim.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_a_claim_for_a_revoked_recipient_does_not_launch() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000143";
    let (r, rh, ra) = on_t3_path(&f, thread, '9').await;
    park_and_release(&f, &rh, &ra, '9').await;
    let (s, sh) = executor(&f, "fenced-sender", 'a').await;
    let sent = f.call("send", mail(&r, "fenced"), &sh, "alice").await;
    let claim = claim_to(&sent, &r);
    assert_eq!(claim["agent_id"], json!(r), "{sent}");
    f.recover(&[&r]).await;
    let fence = f
        .call(
            "host_report",
            json!({"wake_id": claim["wake_id"], "token": claim["token"], "state": "spawning"}),
            &sh,
            "alice",
        )
        .await;
    assert_eq!(fence["launch"], json!(false), "{fence}");
    assert_eq!(fence["outcome"], json!("recipient_restored"), "{fence}");
    assert_eq!(f.column(&s, "executor_suspended").await, json!(false));
    let rings = f.rings(&r).await;
    assert_eq!(rings[0].1.as_deref(), Some("pending"), "{rings:?}");
    assert_eq!(rings[0].2, None);
    let charged = f
        .rows(
            "SELECT count(*) FROM coordination_wakes WHERE recipient_agent_id=$1 \
             AND (cap_charged OR spawned_at IS NOT NULL)",
            &[&r],
        )
        .await[0]
        .get::<_, i64>(0);
    assert_eq!(charged, 0, "a claim that did not launch costs nothing");
}

/// #2576, the advice: a receipt names a recipient's T3 thread, with the line
/// to send there, only while its own session is back since the restore. One
/// recipient is rung through its listener and one through T3 with a ring that
/// failed, and once with one that was sent; the same replays named the thread,
/// or said it was rung, before the restore. The listener's receipts name it
/// again after the recipient attached. The Stop gate holds no turn open for
/// the restored T3 mail either.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_receipts_name_no_thread_of_a_restored_recipient() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000144";
    let host = json!({"kind": "t3", "thread_id": thread, "env": ENV});
    // On its listener: a route, no executor declared.
    let (l, lh) = f.register("alice", "listener recipient", claude()).await;
    let la = f
        .call(
            "attach",
            json!({"attachment_id": tag('a'), "host": host}),
            &lh,
            "alice",
        )
        .await;
    park_and_release(&f, &lh, &la, 'a').await;
    let other = "mcp:00000000-0000-4000-8000-000000000145";
    let (t, th, ta) = on_t3_path(&f, other, 'b').await;
    park_and_release(&f, &th, &ta, 'b').await;
    let (s, mut sh) = executor(&f, "advised-sender", 'c').await;
    sh.remove(crate::board::dispatch::HOST_CLAIMS_HEADER);
    f.call("send", mail(&l, "advice-l"), &sh, "alice").await;
    f.call("send", mail(&t, "advice-t"), &sh, "alice").await;
    f.rows(
        "UPDATE coordination_wakes SET host_state='failed' WHERE recipient_agent_id=$1",
        &[&t],
    )
    .await;
    for (to, request, route) in [(&l, "advice-l", thread), (&t, "advice-t", other)] {
        let named = f.call("send", mail(to, request), &sh, "alice").await;
        assert_eq!(named["wake"]["host_thread_id"], json!(route), "{named}");
    }
    let held = f.gate(&t, 'b', Some(1), None, None).await;
    assert_eq!(held["reason"], json!("t3_mail"), "{held}");

    f.recover(&[&l, &t, &s]).await;
    f.rebind(&s, &sh).await;
    f.call(
        "attach",
        json!({"attachment_id": tag('d'), "executor": {"env": ENV}}),
        &sh,
        "alice",
    )
    .await;
    let nameless = |sent: &Value| {
        let wake = &sent["wake"];
        assert_eq!(wake["decision"], json!("no_path"), "{sent}");
        assert!(wake.get("host_thread_id").is_none(), "{sent}");
        assert!(wake.get("host_env").is_none(), "{sent}");
        assert_eq!(wake["fallback_paths"], json!([]), "{sent}");
        assert!(!wake.to_string().contains("t3_thread_send"), "{sent}");
    };
    for rebound in [false, true] {
        if rebound {
            f.rebind(&l, &lh).await;
            f.rebind(&t, &th).await;
        }
        for state in ["sent", "failed"] {
            f.rows(
                "UPDATE coordination_wakes SET host_state=$2 WHERE recipient_agent_id=$1",
                &[&t, &state],
            )
            .await;
            for (to, request) in [(&l, "advice-l"), (&t, "advice-t")] {
                nameless(&f.call("send", mail(to, request), &sh, "alice").await);
            }
        }
    }
    let fresh = f.call("send", mail(&l, "advice-new"), &sh, "alice").await;
    nameless(&fresh);
    assert!(
        fresh["wake"]["fallback"]
            .as_str()
            .unwrap()
            .starts_with(crate::board::wake::HOST_RESTORED),
        "{fresh}"
    );
    let free = f.gate(&t, 'b', Some(1), None, None).await;
    assert_eq!(free["gate"], json!("allow"), "{free}");

    // Its own session attached and left: the ordinary advice again.
    let back = f
        .call(
            "attach",
            json!({"attachment_id": tag('e'), "host": host}),
            &lh,
            "alice",
        )
        .await;
    f.call(
        "detach",
        json!({"attachment_id": tag('e'), "generation": back["generation"]}),
        &lh,
        "alice",
    )
    .await;
    // What was sent while it was away replays its first receipt, whose text
    // still holds; it named no thread and names none now.
    nameless(&f.call("send", mail(&l, "advice-new"), &sh, "alice").await);
    for request in ["advice-l", "advice-later"] {
        let named = f.call("send", mail(&l, request), &sh, "alice").await;
        assert_eq!(named["wake"]["host_env"], json!(ENV), "{named}");
        assert_eq!(named["wake"]["host_thread_id"], json!(thread), "{named}");
    }
}

/// §4.9 case 2: a ring whose originator's session ended while the recipient
/// is detached has no carrier, so it is marked `unattended_at` and its
/// receipt says `host_unattended` (near-miss: while the originator is still
/// attached, the receipt does not).
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_a_ring_whose_originator_left_is_unattended() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let thread = "mcp:00000000-0000-4000-8000-000000000138";
    let (r, rh, attached) = on_t3_path(&f, thread, 'e').await;
    park_and_release(&f, &rh, &attached, 'e').await;
    let (s, mut sh) = f.register("alice", "origin-left", claude()).await;
    let joined = f
        .call(
            "attach",
            json!({"attachment_id": tag('f'), "executor": {"env": ENV}}),
            &sh,
            "alice",
        )
        .await;
    strips(&mut sh);
    let sent = f.call("send", mail(&r, "origin-left"), &sh, "alice").await;
    let claim = claim_to(&sent, &r);
    assert_eq!(claim["agent_id"], json!(r), "{sent}");
    // The claim lapses unfenced: the ring is pending again.
    f.shift_claim(&claim, -1.0).await;
    // Replays without the strip header take no claim, only the receipt.
    let mut plain = sh.clone();
    plain.remove(crate::board::dispatch::HOST_CLAIMS_HEADER);
    let live = f
        .call("send", mail(&r, "origin-left"), &plain, "alice")
        .await;
    assert_ne!(live["wake"]["reason"], json!("host_unattended"), "{live}");
    f.call(
        "detach",
        json!({"attachment_id": tag('f'), "generation": joined["generation"]}),
        &sh,
        "alice",
    )
    .await;
    let left = f
        .call("send", mail(&r, "origin-left"), &plain, "alice")
        .await;
    assert_eq!(left["wake"]["reason"], json!("host_unattended"), "{left}");
    let marked = f
        .rows(
            "SELECT unattended_at FROM coordination_wakes WHERE recipient_agent_id=$1",
            &[&r],
        )
        .await;
    assert!(marked[0].get::<_, Option<f64>>(0).is_some());
    let _ = s;
}

/// #2393: the end of a turn with one rung message and a held park takes one
/// board call. A `receive ack=true` returns the text and acknowledges it,
/// after which the gate allows `parked` without a re-park; a status update
/// then keeps the park, its set time and expiry untouched. Near-misses: a
/// receive without ack, a blind ack of mail never returned, a ring whose
/// message row is gone and a second ring each keep the block; a lapsed
/// park is cleared by a status, park_reason null ends a live one, a done
/// status on the same task keeps a done park, and a done status with a new
/// task or any other status after it clears it.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn t3_one_receive_ends_a_parked_turn_and_a_status_keeps_the_park() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (_, sh) = executor(&f, "sender", '1').await;
    let (l, lh) = f.register("alice", "listener", claude()).await;
    f.call("attach", json!({"attachment_id": tag('2')}), &lh, "alice")
        .await;
    f.call(
        "update",
        json!({"task": "upkeep", "park_reason": "waiting_peer", "park_needs": "a review",
               "park_clear_by": "anyone", "park_resume": "merge it"}),
        &lh,
        "alice",
    )
    .await;
    f.rows(
        "UPDATE coordination_agents SET wake_enabled=true WHERE agent_id=$1",
        &[&l],
    )
    .await;
    type Park = (
        Option<String>,
        String,
        String,
        String,
        Option<f64>,
        Option<f64>,
    );
    let park = |row: &tokio_postgres::Row| -> Park {
        (
            row.get(0),
            row.get(1),
            row.get(2),
            row.get(3),
            row.get(4),
            row.get(5),
        )
    };
    let park_sql = "SELECT park_reason,park_needs,park_clear_by,park_resume,park_set_at,\
                    park_expires FROM coordination_agents WHERE agent_id=$1";
    let held = park(&f.rows(park_sql, &[&l]).await[0]);
    let since = crate::board::store::now();
    let gate = |since: f64| f.gate(&l, '2', None, None, Some(since));
    let blocked = json!({"gate": "block", "reason": "rung_since_park"});
    let parked = json!({"gate": "allow", "reason": "parked"});

    let rung = f.call("send", mail(&l, "upkeep-one"), &sh, "alice").await;
    assert_eq!(rung["wake"]["decision"], json!("rung"), "{rung}");
    let id = rung["message_id"].as_str().unwrap().to_string();
    assert_eq!(gate(since).await, blocked);

    // Near-miss: a blind ack of mail no receive returned keeps the block.
    f.call("ack", json!({"message_id": id}), &lh, "alice").await;
    assert_eq!(gate(since).await, blocked);
    f.rows(
        "UPDATE coordination_messages SET acknowledged_at=NULL WHERE message_id=$1",
        &[&id],
    )
    .await;

    // Near-miss: a receive without ack returns the text but keeps the block.
    let read = f.call("receive", json!({}), &lh, "alice").await;
    assert_eq!(read["messages"][0]["message_id"], json!(id), "{read}");
    assert_eq!(gate(since).await, blocked);

    // The one board call: receive with ack returns the text and acknowledges
    // it, and the turn may end with the park as it was.
    let one = f.call("receive", json!({"ack": true}), &lh, "alice").await;
    assert_eq!(
        one["messages"][0]["text"],
        json!("t3 ring test upkeep-one"),
        "{one}"
    );
    let acked = f
        .rows(
            "SELECT acknowledged_at FROM coordination_messages WHERE message_id=$1",
            &[&id],
        )
        .await;
    assert!(acked[0].get::<_, Option<f64>>(0).is_some());
    assert_eq!(gate(since).await, parked);
    assert_eq!(park(&f.rows(park_sql, &[&l]).await[0]), held);

    // A status alone keeps the park, says so, and moves neither its set
    // time nor its expiry; the gate still allows.
    let status = f
        .call(
            "update",
            json!({"status": "reviewing the reply"}),
            &lh,
            "alice",
        )
        .await;
    assert!(
        status["park_kept"]
            .as_str()
            .is_some_and(|line| line.contains("waiting_peer")),
        "{status}"
    );
    assert!(status.get("cleared_park").is_none(), "{status}");
    assert_eq!(status["park_reason"], json!("waiting_peer"), "{status}");
    assert_eq!(park(&f.rows(park_sql, &[&l]).await[0]), held);
    assert_eq!(gate(since).await, parked);
    // Near-miss: the same task resent is no new task; the park stands.
    let same = f
        .call(
            "update",
            json!({"status": "still reviewing", "task": "upkeep"}),
            &lh,
            "alice",
        )
        .await;
    assert!(same["park_kept"].is_string(), "{same}");
    assert!(same.get("cleared_park").is_none(), "{same}");
    assert_eq!(park(&f.rows(park_sql, &[&l]).await[0]), held);

    // Near-miss: a second ring blocks again until it too is read and
    // acknowledged.
    let again = f.call("send", mail(&l, "upkeep-two"), &sh, "alice").await;
    assert_eq!(again["wake"]["decision"], json!("rung"), "{again}");
    assert_eq!(gate(since).await, blocked);
    f.call("receive", json!({"ack": true}), &lh, "alice").await;
    assert_eq!(gate(since).await, parked);

    // Near-miss: a ring whose message row is gone still blocks; a new park
    // after it is what clears it, as before.
    let gone = f.call("send", mail(&l, "upkeep-gone"), &sh, "alice").await;
    assert_eq!(gone["wake"]["decision"], json!("rung"), "{gone}");
    f.rows(
        "DELETE FROM coordination_messages WHERE message_id=$1",
        &[&gone["message_id"].as_str().unwrap()],
    )
    .await;
    assert_eq!(gate(since).await, blocked);
    f.call(
        "update",
        json!({"park_needs": "a second review"}),
        &lh,
        "alice",
    )
    .await;
    assert_eq!(gate(since).await, parked);

    // Near-miss: mail a receive returned that expired before its ack is no
    // longer returned, yet still blocks; a new park after it clears it, as
    // the block text says.
    let lapsing = f
        .call("send", mail(&l, "upkeep-lapsing"), &sh, "alice")
        .await;
    assert_eq!(lapsing["wake"]["decision"], json!("rung"), "{lapsing}");
    let lapsing_id = lapsing["message_id"].as_str().unwrap().to_string();
    let seen = f.call("receive", json!({}), &lh, "alice").await;
    assert_eq!(
        seen["messages"][0]["message_id"],
        json!(lapsing_id),
        "{seen}"
    );
    f.rows(
        "UPDATE coordination_messages SET expires_at=$1 WHERE message_id=$2",
        &[&(crate::board::store::now() - 1.0), &lapsing_id],
    )
    .await;
    let after = f.call("receive", json!({}), &lh, "alice").await;
    assert_eq!(after["messages"], json!([]), "{after}");
    assert_eq!(gate(since).await, blocked);
    f.call(
        "update",
        json!({"park_needs": "a third review"}),
        &lh,
        "alice",
    )
    .await;
    assert_eq!(gate(since).await, parked);

    // A new park over a live one replaces it and keeps that park's expiry,
    // since it gives none (the guide says so).
    let replaced = f
        .call(
            "update",
            json!({"park_reason": "blocked", "park_needs": "CI"}),
            &lh,
            "alice",
        )
        .await;
    assert_eq!(replaced["park_reason"], json!("blocked"), "{replaced}");
    assert_eq!(park(&f.rows(park_sql, &[&l]).await[0]).5, held.5);

    // park_reason null ends a live park; a status over a lapsed one tidies
    // its record away.
    let cleared = f
        .call("update", json!({"park_reason": null}), &lh, "alice")
        .await;
    assert_eq!(cleared["park_reason"], Value::Null, "{cleared}");
    f.call(
        "update",
        json!({"park_reason": "blocked", "park_needs": "CI"}),
        &lh,
        "alice",
    )
    .await;
    f.rows(
        "UPDATE coordination_agents SET park_expires=$1 WHERE agent_id=$2",
        &[&(crate::board::store::now() - 1.0), &l],
    )
    .await;
    let lapsed = f
        .call("update", json!({"status": "back at it"}), &lh, "alice")
        .await;
    assert!(lapsed.get("park_kept").is_none(), "{lapsed}");
    assert!(lapsed.get("cleared_park").is_none(), "{lapsed}");
    assert_eq!(lapsed["park_reason"], Value::Null, "{lapsed}");

    // A done park says nothing is left, and no status text ends it (the
    // conductor's ruling on #2393): done-shaped, in other words, or saying
    // work goes on, on the task it had or with none sent, the park stands
    // and its kept line says how to end it on resuming.
    f.call("update", json!({"park_reason": "done"}), &lh, "alice")
        .await;
    let done_held = park(&f.rows(park_sql, &[&l]).await[0]);
    for body in [
        json!({"status": "done: #1 merged"}),
        json!({"status": "#2401 merged; nothing left"}),
        json!({"status": "Done with the review; now fixing CI"}),
        json!({"status": "done again", "task": "upkeep"}),
    ] {
        let kept = f.call("update", body.clone(), &lh, "alice").await;
        assert!(kept.get("cleared_park").is_none(), "{body} {kept}");
        assert!(
            kept["park_kept"]
                .as_str()
                .is_some_and(|line| line.contains("When you resume work")),
            "{body} {kept}"
        );
        assert_eq!(kept["park_reason"], json!("done"), "{body} {kept}");
        assert_eq!(park(&f.rows(park_sql, &[&l]).await[0]), done_held, "{body}");
    }

    // A task other than the stored one means work resumed, whatever the
    // status says (Codex on 337a43086): it clears the done park and returns
    // what it had.
    let new_task = f
        .call(
            "update",
            json!({"status": "Finished the review; starting the migration", "task": "migration"}),
            &lh,
            "alice",
        )
        .await;
    assert!(new_task.get("park_kept").is_none(), "{new_task}");
    assert_eq!(
        new_task["cleared_park"]["park_reason"],
        json!("done"),
        "{new_task}"
    );
    assert!(
        new_task["warning"]
            .as_str()
            .is_some_and(|line| line.contains("a new task")),
        "{new_task}"
    );
    assert_eq!(new_task["park_reason"], Value::Null, "{new_task}");

    // A new task alone, with no status, ends a done park too.
    f.call("update", json!({"park_reason": "done"}), &lh, "alice")
        .await;
    let task_only = f
        .call("update", json!({"task": "release"}), &lh, "alice")
        .await;
    assert_eq!(
        task_only["cleared_park"]["park_reason"],
        json!("done"),
        "{task_only}"
    );
    assert_eq!(task_only["park_reason"], Value::Null, "{task_only}");

    // And a new task ends a waiting park: the ruling names it for any live
    // park.
    f.call(
        "update",
        json!({"park_reason": "waiting_peer", "park_needs": "a review"}),
        &lh,
        "alice",
    )
    .await;
    let waiting = f
        .call(
            "update",
            json!({"status": "on the hotfix now", "task": "hotfix"}),
            &lh,
            "alice",
        )
        .await;
    assert_eq!(
        waiting["cleared_park"]["park_reason"],
        json!("waiting_peer"),
        "{waiting}"
    );
    assert_eq!(waiting["park_reason"], Value::Null, "{waiting}");

    // Near-miss (Codex on 3b703df0f): a new task alone over a lapsed park
    // leaves its record, so the Stop hook's gate does not count it as this
    // turn's status or park update and still blocks a stale done status.
    f.call(
        "update",
        json!({"status": "done: shipped", "park_reason": "done"}),
        &lh,
        "alice",
    )
    .await;
    f.rows(
        "UPDATE coordination_agents SET park_expires=$1 WHERE agent_id=$2",
        &[&(crate::board::store::now() - 1.0), &l],
    )
    .await;
    let turn = crate::board::store::now();
    let later = f
        .call("update", json!({"task": "later"}), &lh, "alice")
        .await;
    assert!(later.get("cleared_park").is_none(), "{later}");
    assert_eq!(
        f.rows(park_sql, &[&l]).await[0].get::<_, Option<String>>(0),
        Some("done".into())
    );
    assert_eq!(
        gate(turn).await,
        json!({"gate": "block", "reason": "not_updated_this_turn"})
    );
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --t3-rings"]
async fn protected_turn_acks_two_due_rings_without_send() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let (_, sh) = executor(&f, "busy-sender", '9').await;
    for (index, case) in [
        "both",
        "partial",
        "failure",
        "detach",
        "idle",
        "gate",
        "deadline",
        "old-client",
        "release",
    ]
    .into_iter()
    .enumerate()
    {
        let thread = format!("mcp:00000000-0000-4000-8000-00000000008{index}");
        let (r, mut rh, attached) = on_t3_path(&f, &thread, 'a').await;
        f.call(
            "update",
            json!({"park_reason":"waiting_peer","park_needs":"review","park_clear_by":"anyone"}),
            &rh,
            "alice",
        )
        .await;
        let open = beat(&attached, 'a', json!({"turn":2}));
        f.call("heartbeat", open.clone(), &rh, "alice").await;
        for n in 0..2 {
            let sent = f
                .call("send", mail(&r, &format!("busy-{index}-{n}")), &sh, "alice")
                .await;
            assert_eq!(sent["wake"]["route"], "t3");
            assert!(claim_to(&sent, &r).is_null());
        }
        let now = crate::board::store::now();
        f.rows(
            "UPDATE coordination_agents SET t3_opened_at=$1 WHERE agent_id=$2",
            &[&(now - 120.), &r],
        )
        .await;
        let due = f
            .rows(
                "UPDATE coordination_wakes SET ring_at=$1 WHERE recipient_agent_id=$2 \
             AND host_state='pending' RETURNING wake_id",
                &[&(now - 65.), &r],
            )
            .await;
        assert_eq!(due.len(), 2);
        strips(&mut rh);
        rh.insert("x-pl-host-probe".into(), "show".into());
        for _ in 0..2 {
            let poll = f.call("heartbeat", open.clone(), &rh, "alice").await;
            let offer = claim_to(&poll, &r);
            assert!(
                offer.get("token").is_none(),
                "a busy poll issued a send claim"
            );
            assert_eq!(offer["probe"], true);
            assert_eq!(offer["thread_id"], thread);
        }
        // Dropping either probe left both rings available, with no claim
        // lease to time out. A follow-up also uses this path on older clients.
        let mut plain = rh.clone();
        plain.remove("x-pl-host-probe");
        match case {
            "old-client" => {
                let poll = f.call("heartbeat", open, &plain, "alice").await;
                assert!(claim_to(&poll, &r)["token"].is_string());
                continue;
            }
            "release" => {
                // If a stale busy response outlives both executors, there
                // is no process left to deliver a notice. Mail must remain.
                f.call("detach", beat(&attached, 'a', json!({})), &rh, "alice")
                    .await;
                f.call(
                    "detach",
                    json!({"attachment_id":tag('9'),"generation":1}),
                    &sh,
                    "alice",
                )
                .await;
                let (_, other) = executor(&f, "other", '8').await;
                let poll = f.call("agents", json!({}), &other, "alice").await;
                assert!(claim_to(&poll, &r).is_null());
                let unread = f.call("receive", json!({}), &rh, "alice").await;
                assert_eq!(unread["messages"].as_array().unwrap().len(), 2);
                continue;
            }
            "detach" => {
                f.call("detach", beat(&attached, 'a', json!({})), &rh, "alice")
                    .await;
                let reply = f.call("agents", json!({}), &sh, "alice").await;
                assert!(claim_to(&reply, &r)["token"].is_string());
                continue;
            }
            "idle" => {
                let ask = || f.call("agents", json!({"limit":1}), &plain, "alice");
                let (first, second) = tokio::join!(ask(), ask());
                assert_eq!(
                    [first, second]
                        .iter()
                        .filter(|v| claim_to(v, &r)["token"].is_string())
                        .count(),
                    1
                );
                continue;
            }
            "deadline" => {
                f.rows(
                    "UPDATE coordination_wakes SET ring_at=$1 WHERE recipient_agent_id=$2",
                    &[&(now - 600.), &r],
                )
                .await;
                let reply = f.call("heartbeat", open, &rh, "alice").await;
                assert!(claim_to(&reply, &r)["token"].is_string());
                continue;
            }
            "gate" => {
                assert_eq!(
                    f.gate(&r, 'a', Some(2), Some(1), None).await["gate"],
                    "block"
                );
                let reply = f.call("agents", json!({"limit":1}), &plain, "alice").await;
                assert!(claim_to(&reply, &r).is_null());
                f.rows(
                    "UPDATE coordination_wakes SET retry_at=$1 WHERE recipient_agent_id=$2",
                    &[&(now - 1.), &r],
                )
                .await;
                let retry = f.call("heartbeat", open, &rh, "alice").await;
                assert!(claim_to(&retry, &r)["token"].is_string());
                continue;
            }
            "failure" => {
                let end = beat(
                    &attached,
                    'a',
                    json!({"turn_end":{"turn":2,"attachment":tag('a'),"failure":true}}),
                );
                let reply = f.call("heartbeat", end, &rh, "alice").await;
                assert_eq!(claim_to(&reply, &r)["count"], 2);
                continue;
            }
            _ => {}
        }
        let read = f.call("receive", json!({}), &rh, "alice").await;
        let messages = read["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        let ack_count = if case == "partial" { 1 } else { 2 };
        for m in &messages[..ack_count] {
            f.call("ack", json!({"message_id":m["message_id"]}), &rh, "alice")
                .await;
        }
        let close = beat(
            &attached,
            'a',
            json!({"turn":2,"turn_end":{"turn":2,"attachment":tag('a')}}),
        );
        let poll = f.call("heartbeat", close, &rh, "alice").await;
        if case == "partial" {
            assert_eq!(claim_to(&poll, &r)["count"], 1);
        } else {
            assert!(claim_to(&poll, &r).is_null());
            let late = f.call("agents", json!({"limit":1}), &plain, "alice").await;
            assert!(claim_to(&late, &r).is_null());
        }
        let acked = f
            .rows(
                "SELECT message_id FROM coordination_messages WHERE recipient_agent_id=$1 \
            AND acknowledged_at IS NOT NULL",
                &[&r],
            )
            .await;
        assert_eq!(acked.len(), ack_count);
    }
}
