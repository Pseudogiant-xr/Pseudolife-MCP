//! Who holds a lease after a session missed its turn, and how it is told.

use super::*;
use crate::board::store::{Event, append};

const LEASE: &str = "resource";
/// Longer than the 120 s a hold lasts here and than the 60 s after which a
/// session that has not called counts as away; two of them stay within the
/// 300 s a grant waits to be taken up.
const MISSED: f64 = 121.0;

/// Four sessions: A holds [`LEASE`], B, C and D wait for it in that order.
async fn queue(f: &Fixture, ttl: i64, capabilities: Value) -> [Session; 4] {
    let mut out = Vec::new();
    for (label, ttl) in [("A", 120), ("B", ttl), ("C", ttl), ("D", ttl)] {
        let s = f.session(label, "p", capabilities.clone()).await;
        f.call(&s, "lease", json!({"name": LEASE, "ttl": ttl}))
            .await;
        out.push(s);
    }
    out.try_into().unwrap_or_else(|_| unreachable!())
}

/// The lease's holder, then its queue. The listing first settles the lease:
/// a hold that ran out ends and the next waiter gets its turn.
async fn line(f: &Fixture) -> Vec<String> {
    let listed = f
        .app
        .board
        .dispatch(
            "leases",
            object(json!({"name": LEASE})),
            &HashMap::new(),
            CALLER,
        )
        .await
        .unwrap();
    let lease = &listed["leases"][0];
    let mut out = vec![lease["holder"]["agent_id"].as_str().unwrap().to_string()];
    for waiter in lease["queue"].as_array().unwrap() {
        out.push(waiter["agent_id"].as_str().unwrap().to_string());
    }
    out
}

fn ids(sessions: &[&Session]) -> Vec<String> {
    sessions.iter().map(|s| s.id.clone()).collect()
}

/// The session calls the board, so it counts as there.
async fn checks_in(f: &Fixture, s: &Session) {
    f.call(s, "update", json!({"status": "ready"})).await;
}

async fn release(f: &Fixture, s: &Session) {
    f.call(s, "release", json!({"name": LEASE})).await;
}

/// The grant notices in `s`'s mailbox: the daemon's, and no approval.
async fn notices(f: &Fixture, s: &Session) -> Vec<String> {
    let mut out = Vec::new();
    for m in f.pending(s).await {
        if m["sender_principal"] == "daemon" {
            assert_eq!(m["origin"], "agent", "{m}");
            let text = m["text"].as_str().unwrap();
            assert!(text.contains("grants no user approval"), "{m}");
            out.push(text.to_string());
        }
    }
    out
}

/// `lease-grant-recovery`: a waiter that misses its turn is queued once
/// more, behind the next holder and ahead of the rest; missing the second
/// turn too, it leaves the queue. Each turn brings one notice.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_missed_turn_is_given_once_more_behind_the_next_holder() {
    let f = Fixture::new(|_| {}).await;
    let [a, b, c, d] = queue(&f, 120, json!({"ring": true})).await;
    release(&f, &a).await;
    assert_eq!(line(&f).await, ids(&[&b, &c, &d]));
    assert_eq!(notices(&f, &b).await.len(), 1);

    // B never took the lease up.
    f.age(MISSED).await;
    checks_in(&f, &c).await;
    checks_in(&f, &d).await;
    assert_eq!(line(&f).await, ids(&[&c, &b, &d]), "B waits behind C");

    checks_in(&f, &b).await;
    release(&f, &c).await;
    assert_eq!(line(&f).await, ids(&[&b, &d]), "B's second turn");
    assert_eq!(notices(&f, &b).await.len(), 2);

    f.age(MISSED).await;
    checks_in(&f, &d).await;
    assert_eq!(line(&f).await, ids(&[&d]), "B had its second turn");
}

/// `lease-waiter-liveness`: a waiter that stopped checking in is passed over
/// but keeps its place, and gets the lease once it is back. Asking for the
/// lease counts as being back, in that same call.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn an_absent_waiter_is_passed_over_and_keeps_its_place() {
    let f = Fixture::new(|_| {}).await;
    let [_, b, c, d] = queue(&f, 120, json!({"ring": true})).await;
    f.age(MISSED).await;
    checks_in(&f, &c).await;
    checks_in(&f, &d).await;
    assert_eq!(line(&f).await, ids(&[&c, &b, &d]), "B is away, C is not");

    // An idle session's attachment alone shows it is there.
    f.listen(&b).await;
    f.sql(
        "UPDATE coordination_agents SET last_activity=last_activity-$1 WHERE agent_id=$2",
        &[&MISSED, &b.id],
    )
    .await;
    release(&f, &c).await;
    assert_eq!(line(&f).await, ids(&[&b, &d]), "B is back in its place");

    f.age(MISSED).await;
    let asked = f.call(&d, "lease", json!({"name": LEASE})).await;
    assert_eq!(asked["state"], "held", "{asked}");
    assert_eq!(line(&f).await, ids(&[&d, &b]));
    assert_eq!(
        notices(&f, &d).await.len(),
        0,
        "D's own call told it that it holds the lease"
    );
}

/// `lease-accepted-grant`: a session that took its granted lease up and then
/// let it run out had its turn: it is not queued again.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_lease_taken_up_and_left_to_run_out_earns_no_second_turn() {
    let f = Fixture::new(|_| {}).await;
    let [a, b, c, d] = queue(&f, 600, json!({"ring": true})).await;
    release(&f, &a).await;
    // Shorter than the 300 s B had to take it up, so only B's acceptance
    // tells this hold from a missed turn.
    let taken = f
        .call(&b, "lease", json!({"name": LEASE, "ttl": 120}))
        .await;
    assert_eq!(taken["state"], "held", "{taken}");

    f.age(MISSED).await;
    checks_in(&f, &c).await;
    assert_eq!(line(&f).await, ids(&[&c, &d]));
}

/// The listening B is woken for its lease ahead of A's urgent mail from
/// before and after the grant.
async fn a_grant_rings_first(capabilities: Value, parked: bool) {
    let f = Fixture::new(|_| {}).await;
    let [a, b, _, _] = queue(&f, 120, capabilities).await;
    if parked {
        f.call(
            &b,
            "update",
            json!({"park_reason": "needs_resource", "park_needs": LEASE,
                   "park_clear_by": "maintainer"}),
        )
        .await;
    }
    let generation = f.listen(&b).await;
    f.mail(&a, &b, true).await;
    release(&f, &a).await;
    f.mail(&a, &b, true).await;
    let peers = f
        .count(
            "SELECT count(*) FROM coordination_wakes WHERE recipient_agent_id=$1 \
             AND reason='urgent'",
            &[&b.id],
        )
        .await;
    assert_eq!(peers, 2, "both of A's messages ask for B's attention");
    let offered = f.offer(&b, generation).await;
    assert_eq!(wake(&offered), ("rung", "lease_grant"), "{offered}");
}

/// `lease-grant-offer`: a listening Codex session that is not parked. The
/// `codex` key itself, not its value, marks a Codex client.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_listening_session_hears_of_its_lease_before_urgent_mail() {
    a_grant_rings_first(json!({"ring": true, "codex": false}), false).await;
}

/// `lease-grant-parked-offer`: a Codex session parked for the resource.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_parked_session_hears_of_its_lease_before_urgent_mail() {
    a_grant_rings_first(json!({"ring": true, "codex": false}), true).await;
}

/// `lease-grant-claude-offer`: the same park on a client that is not Codex.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_parked_claude_session_hears_of_its_lease_before_urgent_mail() {
    a_grant_rings_first(json!({"ring": true}), true).await;
}

/// Grant each named lease to its session as `settle` commits it, the daemon
/// stopping before it told anyone.
async fn grant_untold(f: &Fixture, grants: &[(String, &Session)]) {
    let mut conn = f.app.board.conn.lock().await;
    let tx = conn.client().await.unwrap().transaction().await.unwrap();
    let at = now();
    let mut events = Vec::new();
    for (name, to) in grants {
        let fence: i64 = tx
            .query_one(
                "INSERT INTO coordination_leases (name,holder_agent_id,holder_principal,fence,\
                 acquired_at,expires_at) VALUES ($1,$2,$3,nextval('coordination_lease_fence'),\
                 $4,$5) RETURNING fence",
                &[name, &to.id, &CALLER, &at, &(at + 300.0)],
            )
            .await
            .unwrap()
            .get(0);
        let payload = json!({"name": name, "fence": fence, "window": 300, "expect": null,
                             "purpose": ""});
        events.push(
            Event::new("lease_grant", &payload)
                .actor("daemon")
                .agent(&to.id),
        );
    }
    append(&tx, events, at, None).await.unwrap();
    tx.commit().await.unwrap();
}

/// `lease-notice-pages`: the daemon looks for untold grants in batches of 50.
/// Behind a batch it cannot deliver, the first grant of the next batch and a
/// grant two batches on are still announced, once each. The held-back ones all
/// follow when their mailbox has room, at most 60 messages a minute.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn grants_that_cannot_be_announced_do_not_hold_back_a_later_one() {
    let f = Fixture::new(|_| {}).await;
    let a = f.session("A", "p", json!({})).await;
    let full = f.session("full mailbox", "p", json!({})).await;
    let c = f.session("C", "p", json!({})).await;
    let d = f.session("D", "p", json!({})).await;
    f.mail(&a, &full, false).await;
    let first = f.pending(&full).await[0]["message_id"]
        .as_str()
        .unwrap()
        .to_string();
    // 256 pending messages are the most a mailbox takes.
    f.copy_message(&first, 255, 1.0).await;

    let grants: Vec<(String, &Session)> = (0..105)
        .map(|n| {
            let to = match n {
                50 => &c,
                104 => &d,
                _ => &full,
            };
            (format!("grant-{n:03}"), to)
        })
        .collect();
    grant_untold(&f, &grants).await;

    for (s, grant) in [(&c, "grant-050"), (&d, "grant-104")] {
        let told = notices(&f, s).await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains(grant), "{told:?}");
        assert_eq!(notices(&f, s).await, told, "announced once");
    }
    let sent = "SELECT count(*) FROM coordination_messages WHERE recipient_agent_id=$1 \
                AND sender_principal='daemon'";
    assert_eq!(f.count(sent, &[&full.id]).await, 0);

    f.sql(
        "DELETE FROM coordination_messages WHERE recipient_agent_id=$1",
        &[&full.id],
    )
    .await;
    // As many as one call returns; the last of the 103 are sent a minute on.
    assert_eq!(notices(&f, &full).await.len(), 50);
    f.age(61.0).await;
    notices(&f, &full).await;
    assert_eq!(f.count(sent, &[&full.id]).await, 103);
    for s in [&c, &d] {
        assert_eq!(f.count(sent, &[&s.id]).await, 1);
    }
}
