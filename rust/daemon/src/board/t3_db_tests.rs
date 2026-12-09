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
        let dsn = std::env::var("PL_W2F_BOARD_DSN").expect("owned board fixture DSN");
        let parsed = crate::storage::parse_dsn(&dsn).unwrap();
        assert!(
            parsed
                .get_dbname()
                .is_some_and(|n| n.starts_with("pl_cf_w2f_"))
        );
        assert_eq!(parsed.get_ports(), &[5434]);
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
