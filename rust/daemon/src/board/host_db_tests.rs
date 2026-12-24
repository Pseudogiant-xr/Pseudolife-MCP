//! Spec 2026-12-09 board wake, phase 1, through `dispatch` on a disposable
//! bank: attach's `host`, one live route per thread (with the takeover from
//! a detached holder), the redacted list, the receipts by sender principal
//! and the park result. Run through `python -m board.boundary
//! --host-identity` (the test PostgreSQL and the offline embedding fixture,
//! since a send waits for the full service). Ids are synthetic placeholders.
//! Also `agents`' `episode_rows` count (#2390), through `--episode-rows`.

use crate::board::Board;
use crate::board::store::PARK_T3_CLAUDE;
use crate::board::wake::{HOST_FALLBACK_OTHER, HOST_FALLBACK_OWNER, HOST_UNATTENDED};
use crate::config::DaemonEnv;
use crate::service::Service;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
/// What every parked recipient here waits on; every send clears it, so a
/// send is decided on the recipient's listener, as a receipt is today.
const NEED: &str = "a reply";
const FIXED_LINE: &str =
    "`Pseudolife board: mail is waiting for you; read it with memory_message receive.`";

type Headers = HashMap<String, String>;

fn params(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn claude() -> Value {
    json!({"pull": true, "channel": false, "resumable": true, "ring": true})
}

fn route() -> Value {
    json!({"kind": "t3", "thread_id": THREAD, "env": ENV})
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

    async fn sql(&self, statement: &str, agent: &str) -> Vec<tokio_postgres::Row> {
        let storage = self.service.snapshot().storage.unwrap();
        storage.client().query(statement, &[&agent]).await.unwrap()
    }

    /// Long idle, so a send is decided on the listener, not as `hinted`.
    async fn idle(&self, agent: &str) {
        self.sql(
            "UPDATE coordination_agents SET last_activity=last_activity-100000 \
             WHERE agent_id=$1 RETURNING agent_id",
            agent,
        )
        .await;
    }

    async fn route_of(&self, agent: &str) -> (Option<String>, Option<String>, Option<String>, i64) {
        let r = &self
            .sql(
                "SELECT host_kind,host_thread_id,host_env,host_generation \
                 FROM coordination_agents WHERE agent_id=$1",
                agent,
            )
            .await[0];
        (r.get(0), r.get(1), r.get(2), r.get(3))
    }

    async fn send(&self, h: &Headers, principal: &str, to: &str, request: &str) -> Value {
        self.call(
            "send",
            json!({"to": to, "text": "host identity proof", "request_id": request, "clears": NEED}),
            h,
            principal,
        )
        .await
    }

    async fn park(&self, h: &Headers, principal: &str) -> Value {
        self.call(
            "update",
            json!({"park_reason": "waiting_peer", "park_needs": NEED, "park_clear_by": "anyone"}),
            h,
            principal,
        )
        .await
    }

    async fn row_in_list(&self, h: &Headers, principal: &str, agent: &str) -> (Value, String) {
        let listed = self.call("agents", json!({}), h, principal).await;
        let row = listed["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agent_id"] == agent)
            .cloned()
            .unwrap_or_else(|| panic!("{agent} not listed for {principal}: {listed}"));
        (row, listed.to_string())
    }
}

fn no_ids(text: &str, what: &str) {
    assert!(
        !text.contains(THREAD) && !text.contains(ENV),
        "{what} carries a route id: {text}"
    );
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --host-identity"]
async fn host_identity_through_dispatch() {
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();

    // Admission (test 2): a T3 Claude row with a route.
    let (r, rh) = f.register("alice", "recipient", claude()).await;
    let attached = f.attach(&rh, "alice", 'a', Some(route())).await;
    assert_eq!(attached["host"], json!({"kind": "t3", "generation": 1}));
    no_ids(&attached.to_string(), "the attach reply");
    assert_eq!(
        f.route_of(&r).await,
        (Some("t3".into()), Some(THREAD.into()), Some(ENV.into()), 1)
    );
    let event = f
        .sql(
            "SELECT payload FROM coordination_events WHERE agent_id=$1 AND event='attach' \
             ORDER BY seq DESC LIMIT 1",
            &r,
        )
        .await;
    let event: String = event[0].get(0);
    no_ids(&event, "the attach audit event");
    assert!(event.contains("\"host\""), "{event}");

    // Recover the fence without renewing the attachment or revealing a
    // different attachment's fence, even to a caller with this mailbox key.
    let lease_sql = "SELECT lease_until FROM coordination_agents WHERE agent_id=$1";
    let lease: f64 = f.sql(lease_sql, &r).await[0].get(0);
    let attachment = json!({"attachment_id":"a".repeat(32)});
    assert_eq!(
        f.call("attachment", attachment.clone(), &rh, "alice").await,
        json!({"generation":attached["generation"]})
    );
    let install = json!({"attachment_id":attachment["attachment_id"],"install":true});
    let recovered = f.call("attachment", install, &rh, "alice").await;
    assert_eq!(recovered["generation"], attached["generation"]);
    assert_eq!(recovered["host"], attached["host"]);
    assert_eq!(recovered["wake_enabled"], false);
    assert!(recovered["lease_remaining"].as_f64().unwrap() > 0.0);
    assert!(recovered.get("wake").is_none());
    no_ids(&recovered.to_string(), "the installation lookup");
    for (id, principal, code) in [
        ('b', "alice", "stale_attachment"),
        ('a', "bob", "invalid_credential"),
    ] {
        let err = f
            .board
            .dispatch(
                "attachment",
                params(json!({"attachment_id":id.to_string().repeat(32),"install":true})),
                &rh,
                principal,
            )
            .await
            .unwrap_err();
        assert_eq!(err.public().code, code);
    }
    assert_eq!(f.sql(lease_sql, &r).await[0].get::<_, f64>(0), lease);
    assert_eq!(
        f.sql(
            "SELECT count(*) FROM coordination_events WHERE agent_id=$1 AND event='attach'",
            &r
        )
        .await[0]
            .get::<_, i64>(0),
        1
    );

    // Redaction (test 5): host_kind for everyone, never the ids.
    let (_s, sh) = f.register("alice", "owner sender", json!({})).await;
    let (_b, bh) = f.register("bob", "other sender", json!({})).await;
    for (h, p) in [(&sh, "alice"), (&bh, "bob")] {
        let (row, text) = f.row_in_list(h, p, &r).await;
        assert_eq!(row["host_kind"], json!("t3"), "{p}");
        assert!(row.get("host_refused").is_none());
        no_ids(&text, "the list");
    }

    // The park result (test 6a). The park stands for the receipts below:
    // only a parked recipient's mail is decided on its listener.
    let parked = f.park(&rh, "alice").await;
    assert_eq!(parked["warning"], json!(PARK_T3_CLAUDE), "{parked}");

    // Receipts (test 6): attached, today's forecast.
    f.idle(&r).await;
    let sent = f.send(&sh, "alice", &r, "attached").await;
    assert_ne!(sent["wake"]["reason"], json!("host_unattended"), "{sent}");
    no_ids(&sent.to_string(), "an attached row's receipt");

    // Detached: host_unattended; ids and the fixed line for the owner only.
    f.detach(&rh, "alice", &attached, 'a').await;
    let err = f
        .board
        .dispatch("attachment", params(attachment), &rh, "alice")
        .await
        .unwrap_err();
    assert_eq!(err.public().code, "stale_attachment");
    f.idle(&r).await;
    let owner = f.send(&sh, "alice", &r, "owner").await;
    let w = &owner["wake"];
    assert_eq!(
        (&w["decision"], &w["reason"]),
        (&json!("no_path"), &json!("host_unattended")),
        "{owner}"
    );
    assert_eq!(w["host_thread_id"], json!(THREAD));
    assert_eq!(w["host_env"], json!(ENV));
    assert_eq!(
        w["fallback"],
        json!(format!("{HOST_UNATTENDED} {HOST_FALLBACK_OWNER}"))
    );
    assert!(w["fallback"].as_str().unwrap().contains(FIXED_LINE));
    let other = f.send(&bh, "bob", &r, "other").await;
    assert_eq!(other["wake"]["reason"], json!("host_unattended"), "{other}");
    assert_eq!(
        other["wake"]["fallback"],
        json!(format!("{HOST_UNATTENDED} {HOST_FALLBACK_OTHER}"))
    );
    assert_eq!(other["wake"]["fallback_paths"], json!([]));
    no_ids(&other.to_string(), "a non-owner's send result");
    // A retry of the same send replays the stored receipt: still no ids.
    let replay = f.send(&bh, "bob", &r, "other").await;
    no_ids(&replay.to_string(), "a non-owner's replayed send result");
    // The non-owner's history of its own sent mail carries no ids either.
    let history = f.call("history", json!({}), &bh, "bob").await;
    no_ids(&history.to_string(), "a non-owner's history");

    // Near-miss (ruling 3, same principal only): another principal's claim
    // on a detached holder's route is refused and displaces nothing; the
    // holder keeps its route and its receipt.
    let (foreign, fh) = f.register("bob", "foreign claimant", claude()).await;
    let claim = f.attach(&fh, "bob", 'f', Some(route())).await;
    assert_eq!(
        claim["host"],
        json!({"kind": "t3", "refused": "duplicate_route"})
    );
    assert_eq!(f.route_of(&foreign).await.1, None);
    assert_eq!(
        f.route_of(&r).await,
        (Some("t3".into()), Some(THREAD.into()), Some(ENV.into()), 1)
    );
    f.idle(&r).await;
    let kept = f.send(&sh, "alice", &r, "kept").await;
    assert_eq!(kept["wake"]["reason"], json!("host_unattended"), "{kept}");
    assert_eq!(kept["wake"]["host_thread_id"], json!(THREAD));
    // Near-miss: the owner's retry while the route is unchanged replays the
    // receipt with its ids.
    let kept_again = f.send(&sh, "alice", &r, "kept").await;
    assert_eq!(kept_again["wake"], kept["wake"]);

    // Takeover (ruling 3): a new row naming the route of a detached holder
    // takes it; the old row is superseded (#2478): it keeps the thread's ids
    // to name the thread's current session but holds no route.
    let (r2, r2h) = f.register("alice", "provider again", claude()).await;
    let attached2 = f.attach(&r2h, "alice", 'b', Some(route())).await;
    assert_eq!(attached2["host"], json!({"kind": "t3", "generation": 1}));
    assert_eq!(
        f.route_of(&r).await,
        (Some("t3".into()), Some(THREAD.into()), Some(ENV.into()), 1)
    );
    let refused_as: Option<String> = f
        .sql(
            "SELECT host_refused FROM coordination_agents WHERE agent_id=$1",
            &r,
        )
        .await[0]
        .get(0);
    assert_eq!(refused_as.as_deref(), Some("superseded"));
    // The owner's retry of a send from before the takeover replays without
    // the ids, which would now reach r2's session: the unread message moved
    // to r2 with the takeover (#2478), and the replay says so.
    let replayed = f.send(&sh, "alice", &r, "owner").await;
    assert_eq!(replayed["wake"]["reason"], json!("moved_to_successor"));
    assert_eq!(replayed["recipient_agent_id"], json!(r2));
    no_ids(&replayed.to_string(), "a replay after the takeover");
    let event = f
        .sql(
            "SELECT payload FROM coordination_events WHERE agent_id=$1 AND event='attach' \
             ORDER BY seq DESC LIMIT 1",
            &r2,
        )
        .await;
    let event: String = event[0].get(0);
    assert!(event.contains(&r), "the takeover is audited: {event}");
    f.idle(&r).await;
    // A new send to the displaced row is refused with the thread's current
    // address and carries no route ids (#2478).
    let stale = f
        .board
        .dispatch(
            "send",
            params(
                json!({"to": r, "text": "host identity proof", "request_id": "stale",
                          "clears": NEED}),
            ),
            &sh,
            "alice",
        )
        .await
        .expect_err("a send to a superseded address is refused")
        .public();
    assert_eq!(stale.code, "recipient_superseded");
    let detail = stale.detail.unwrap_or_default();
    assert!(detail.contains(&r2), "{detail}");
    no_ids(&detail, "the displaced row's refusal");

    // Near-miss: a live holder is never displaced; the claimant is refused.
    let (r3, r3h) = f.register("alice", "nested", claude()).await;
    let refused = f.attach(&r3h, "alice", 'c', Some(route())).await;
    assert_eq!(
        refused["host"],
        json!({"kind": "t3", "refused": "duplicate_route"})
    );
    assert_eq!(
        f.route_of(&r2).await,
        (Some("t3".into()), Some(THREAD.into()), Some(ENV.into()), 1)
    );
    assert_eq!(f.route_of(&r3).await.1, None);
    // Only the row's own principal sees why.
    let (mine, _) = f.row_in_list(&sh, "alice", &r3).await;
    assert_eq!(mine["host_refused"], json!("duplicate_route"));
    let (theirs, _) = f.row_in_list(&bh, "bob", &r3).await;
    assert!(theirs.get("host_refused").is_none());
    assert_eq!(theirs["host_kind"], json!("t3"));

    // A Codex row claiming a route is refused by the daemon alone (ruling 4).
    let codex = json!({"pull": true, "channel": false, "codex": false, "resumable": true});
    let (c, ch) = f.register("alice", "codex", codex).await;
    let other_thread = json!({"kind": "t3", "thread_id": "mcp:launch:0123abcd", "env": ENV});
    let reply = f.attach(&ch, "alice", 'd', Some(other_thread)).await;
    assert_eq!(reply["host"], json!({"kind": "t3", "refused": "no_marker"}));
    assert_eq!(f.route_of(&c).await.1, None);

    // An older client's attach (no host) clears the route and keeps the
    // generation; the row's receipts are today's (ruling, test 4).
    let again = f.attach(&r2h, "alice", 'b', None).await;
    assert!(again.get("host").is_none(), "{again}");
    assert_eq!(f.route_of(&r2).await, (None, None, None, 1));
    f.detach(&r2h, "alice", &again, 'b').await;
    // Near-miss (6a): a park on a row without a host gets no T3 line.
    let plain_park = f.park(&r2h, "alice").await;
    assert!(plain_park.get("warning").is_none(), "{plain_park}");
    f.idle(&r2).await;
    let older = f.send(&sh, "alice", &r2, "older").await;
    // Today's receipt: these rows registered without a ring_armed_until
    // key, so a row with no route reads listener_unknown.
    assert_eq!(
        (&older["wake"]["decision"], &older["wake"]["reason"]),
        (&json!("no_path"), &json!("listener_unknown")),
        "{older}"
    );
    no_ids(&older.to_string(), "an older client's row's receipt");
    // Admitted again: a new generation (it never decreases).
    let back = f.attach(&r2h, "alice", 'e', Some(route())).await;
    assert_eq!(back["host"], json!({"kind": "t3", "generation": 2}));
    // Near-miss (6a): a plain status update over a standing park keeps it
    // (#2393) and says so in park_kept, with no T3 line.
    let kept = f
        .call("update", json!({"status": "working"}), &rh, "alice")
        .await;
    assert!(kept.get("warning").is_none(), "{kept}");
    assert!(kept.get("cleared_park").is_none(), "{kept}");
    assert!(
        kept["park_kept"]
            .as_str()
            .is_some_and(|l| l.contains("stands")),
        "{kept}"
    );
    // Near-miss (6a): an update that clears a standing park (a new task,
    // #2393) gets today's cleared-park warning, not the T3 line.
    let cleared = f
        .call(
            "update",
            json!({"status": "working", "task": "a new task"}),
            &rh,
            "alice",
        )
        .await;
    assert_ne!(cleared["warning"], json!(PARK_T3_CLAUDE), "{cleared}");
    assert!(cleared.get("cleared_park").is_some(), "{cleared}");

    // The route lock serialises admission: while another transaction holds
    // a route's lock, an attach naming that route waits for it, so two
    // attaches can never both find the route free.
    let thread2 = "mcp:00000000-0000-4000-8000-000000000002";
    let dsn = super::fixture_dsn::board_dsn();
    let (mut holder, connection) = tokio_postgres::connect(&dsn, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let tx = holder.transaction().await.unwrap();
    let key = format!("coordination-host-route:{ENV}:{thread2}");
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&key],
    )
    .await
    .unwrap();
    let (_r4, r4h) = f.register("alice", "lock probe", claude()).await;
    let route2 = json!({"kind": "t3", "thread_id": thread2, "env": ENV});
    let finished = std::sync::atomic::AtomicBool::new(false);
    let attach = async {
        let reply = f.attach(&r4h, "alice", 'g', Some(route2)).await;
        finished.store(true, std::sync::atomic::Ordering::SeqCst);
        (reply, std::time::Instant::now())
    };
    // Release only once PostgreSQL shows the attach waiting on this route's
    // lock (a bigint advisory key is classid = high and objid = low 32 bits),
    // or as soon as the attach finishes without waiting, which the ordering
    // assertion below then reports.
    let release = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let waiting: bool = tx
                .query_one(
                    "WITH k AS (SELECT hashtextextended($1, 0) AS v) \
                     SELECT EXISTS(SELECT 1 FROM pg_locks l, k \
                     WHERE l.locktype = 'advisory' AND NOT l.granted AND l.objsubid = 1 \
                     AND l.classid::bigint = ((k.v >> 32) & 4294967295) \
                     AND l.objid::bigint = (k.v & 4294967295))",
                    &[&key],
                )
                .await
                .unwrap()
                .get(0);
            if waiting || finished.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the attach neither waited on the route lock nor finished"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let at = std::time::Instant::now();
        tx.rollback().await.unwrap();
        at
    };
    let ((reply, done), released) = tokio::join!(attach, release);
    assert!(
        done >= released,
        "the attach did not wait for the route lock"
    );
    assert_eq!(reply["host"], json!({"kind": "t3", "generation": 1}));

    // Queue a notice through the store so no dispatch has drained it yet.
    // Both an admitted lookup and a refused mailbox key must leave it for
    // an ordinary board action to send.
    let (holder, holder_headers) = f.register("alice", "lease holder", json!({})).await;
    let (waiter, waiter_headers) = f.register("bob", "lease waiter", json!({})).await;
    let attached = f.attach(&waiter_headers, "bob", 'd', None).await;
    let name = json!("attachment-lookup-outbox");
    {
        let mut conn = f.board.conn.lock().await;
        let client = conn.client().await.unwrap();
        let store = &f.board.store;
        let key = &holder_headers["x-pl-agent-key"];
        store
            .acquire_lease(client, "alice", &holder, key, &name, None, None, None)
            .await
            .unwrap();
        let queued = store
            .acquire_lease(
                client,
                "bob",
                &waiter,
                &waiter_headers["x-pl-agent-key"],
                &name,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(queued["state"], "queued");
        assert_eq!(
            store
                .release_lease(client, "alice", &holder, key, &name)
                .await
                .unwrap()["released"],
            true
        );
    }
    let grants = f
        .sql(
            "SELECT 1 FROM coordination_events WHERE event='lease_grant' AND agent_id=$1",
            &waiter,
        )
        .await;
    assert_eq!(grants.len(), 1);
    let notices = "SELECT 1 FROM coordination_messages WHERE recipient_agent_id=$1 AND request_id LIKE 'lease-grant:%'";
    assert!(f.sql(notices, &waiter).await.is_empty());

    let attachment = json!({"attachment_id":"d".repeat(32)});
    let refused = f
        .board
        .dispatch(
            "attachment",
            params(attachment.clone()),
            &waiter_headers,
            "alice",
        )
        .await
        .unwrap_err();
    assert_eq!(refused.public().code, "invalid_credential");
    let after_refusal = f.sql(notices, &waiter).await.len();
    let lookup = f
        .call("attachment", attachment, &waiter_headers, "bob")
        .await;
    assert_eq!(lookup["generation"], attached["generation"]);
    let after_lookup = f.sql(notices, &waiter).await.len();
    assert_eq!(
        (after_refusal, after_lookup),
        (0, 0),
        "attachment lookup drained the lease notice"
    );
    f.call("agents", json!({}), &waiter_headers, "bob").await;
    assert_eq!(f.sql(notices, &waiter).await.len(), 1);
}

/// `agents` with `episode` (#2390): the live rows besides the caller that
/// carry that episode, counted whether or not the page shows them, so a
/// lease holder never takes one visible row for the only one.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --episode-rows"]
async fn episode_rows_counts_live_rows_idle_or_not() {
    const EPISODE: &str = "00000000-0000-4000-8000-00000000e902";
    let f = Fixture::new();
    f.service.ensure_init().await.unwrap();
    let register = |principal: &'static str, label: &'static str, episode: &'static str| {
        let f = &f;
        async move {
            let r = f
                .call(
                    "register",
                    json!({"label": label, "episode": episode, "capabilities": {}}),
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
    };
    // The holder asking carries the episode too: it is never counted.
    let (_holder, hh) = register("alice", "holder", EPISODE).await;
    let (_live, _) = register("alice", "live twin", EPISODE).await;
    let (idle, _) = register("alice", "idle twin", EPISODE).await;
    f.idle(&idle).await;
    let (_other, _) = register("bob", "other principal", EPISODE).await;
    let (_gone, gh) = register("alice", "detached twin", EPISODE).await;
    let attached = f.attach(&gh, "alice", 'd', None).await;
    f.detach(&gh, "alice", &attached, 'd').await;
    let (_elsewhere, _) = register("alice", "another session", "another-episode").await;
    // #2390 final review: an attached twin (a session's adapter row) and a
    // twin in another project count too; the hold asks with no project.
    let (_attached_twin, ah) = register("alice", "attached twin", EPISODE).await;
    f.attach(&ah, "alice", 'a', None).await;
    let elsewhere = f
        .call(
            "register",
            json!({"label": "other-project twin", "episode": EPISODE,
                   "project": "another-project", "capabilities": {}}),
            &HashMap::new(),
            "alice",
        )
        .await;
    assert!(elsewhere["agent_id"].is_string(), "{elsewhere}");
    let lifecycles: Vec<String> = f
        .sql(
            "SELECT lifecycle FROM coordination_agents WHERE episode=$1 ORDER BY lifecycle",
            EPISODE,
        )
        .await
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(
        lifecycles.iter().any(|l| l == "attached"),
        "no twin is attached: {lifecycles:?}"
    );

    let listed = f
        .call("agents", json!({"episode": EPISODE}), &hh, "alice")
        .await;
    assert_eq!(listed["episode_rows"], json!(5), "{listed}");
    assert!(
        !listed["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["agent_id"] == idle.as_str()),
        "the idle twin is off the page, so only the count shows it: {listed}"
    );
    let plain = f.call("agents", json!({}), &hh, "alice").await;
    assert!(plain.get("episode_rows").is_none(), "{plain}");
    for bad in [json!(""), json!(7)] {
        let refused = f
            .board
            .dispatch("agents", params(json!({"episode": bad})), &hh, "alice")
            .await;
        assert!(refused.is_err(), "{bad} was accepted: {refused:?}");
    }
}
