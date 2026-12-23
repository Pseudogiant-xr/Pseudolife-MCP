//! Which ring a listening session is handed first, and whose allowance each
//! ring spends, when the maintainer, the conductor and peers all write.

use super::*;

const PROJECT: &str = "recovery-wakes";

#[derive(Clone, Copy, PartialEq)]
enum Authority {
    Conductor,
    Maintainer,
}

impl Authority {
    fn reason(self) -> &'static str {
        match self {
            Authority::Conductor => "conductor",
            Authority::Maintainer => "maintainer_message",
        }
    }
}

/// A project with its conductor, a peer, and a listening Codex session
/// parked until the maintainer approves something.
struct Scene {
    f: Fixture,
    key: Passkey,
    conductor: Session,
    peer: Session,
    recipient: Session,
    generation: i64,
}

impl Scene {
    async fn new(configure: impl FnOnce(&mut CoordinationConfig)) -> Self {
        let f = Fixture::new(configure).await;
        let mut key = f.maintainer().await;
        let conductor = f.session("lead", PROJECT, json!({})).await;
        let peer = f.session("peer", PROJECT, json!({})).await;
        let recipient = f
            .session("recipient", PROJECT, json!({"ring": true, "codex": false}))
            .await;
        f.make_conductor(&mut key, PROJECT, &conductor).await;
        let generation = f.listen(&recipient).await;
        f.call(
            &recipient,
            "update",
            json!({"park_reason": "needs_approval", "park_needs": "maintainer approval",
                   "park_clear_by": "maintainer"}),
        )
        .await;
        Self {
            f,
            key,
            conductor,
            peer,
            recipient,
            generation,
        }
    }

    /// Ordinary mail from the conductor, or a signed message from the
    /// maintainer, which rings the recipient whatever its park says.
    async fn authority_writes(&mut self, who: Authority) {
        let receipt = match who {
            Authority::Conductor => self.f.mail(&self.conductor, &self.recipient, false).await,
            Authority::Maintainer => self
                .f
                .maintainer_mail(&mut self.key, &self.recipient, "an instruction")
                .await["wake"]
                .clone(),
        };
        assert_eq!(wake(&receipt), ("rung", who.reason()), "{receipt}");
    }

    async fn peer_writes(&self) -> Value {
        self.f.mail(&self.peer, &self.recipient, true).await
    }

    async fn offer(&self) -> Value {
        self.f.offer(&self.recipient, self.generation).await
    }
}

/// Each authority message is a ring of its own while the earlier one waits
/// unread, and neither spends the one ring peers are allowed here.
async fn authority_rings_are_separate(who: Authority, cap: &str) {
    let mut s = Scene::new(|c| {
        c.wake.nightly_total = 1;
        if who == Authority::Conductor {
            c.wake.per_recipient_per_hour = 1;
        }
    })
    .await;
    let mut last = 0.0;
    let mut newer = |offered: &Value| {
        let at = offered["ring_at"].as_f64().unwrap();
        assert!(at > last, "the ring at {last} was offered again: {offered}");
        last = at;
    };
    for _ in 0..2 {
        s.authority_writes(who).await;
        let offered = s.offer().await;
        assert_eq!(wake(&offered), ("rung", who.reason()), "{offered}");
        newer(&offered);
    }

    let receipt = s.peer_writes().await;
    assert_eq!(wake(&receipt), ("rung", "urgent"), "{receipt}");
    let offered = s.offer().await;
    assert_eq!(wake(&offered), ("rung", "urgent"), "{offered}");
    newer(&offered);
    let receipt = s.peer_writes().await;
    assert_eq!(wake(&receipt), ("capped", cap), "{receipt}");
}

/// `conductor-wake-offers`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn each_conductor_message_rings_and_leaves_the_peers_allowance() {
    authority_rings_are_separate(Authority::Conductor, "recipient_hour").await;
}

/// `maintainer-wake-offers`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn each_maintainer_message_rings_and_leaves_the_peers_allowance() {
    authority_rings_are_separate(Authority::Maintainer, "nightly").await;
}

/// A waiting authority ring is handed over at once, before an older peer's
/// and undelayed by a newer one's; the peer's follows, to a session that is
/// not parked only as a request for attention.
async fn authority_is_handed_over_first(who: Authority, parked: bool) {
    let mut s = Scene::new(|_| {}).await;
    if !parked {
        s.f.call(&s.recipient, "update", json!({"park_reason": ""}))
            .await;
    }
    s.peer_writes().await;
    s.authority_writes(who).await;
    s.peer_writes().await;

    let offered = s.offer().await;
    assert_eq!(wake(&offered), ("rung", who.reason()), "{offered}");
    assert!(offered["ring_at"].as_f64().unwrap() <= now(), "{offered}");
    let offered = s.offer().await;
    let peers = if parked { "rung" } else { "attention" };
    assert_eq!(wake(&offered), (peers, "urgent"), "{offered}");
}

/// `unserved-conductor-offers`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_parked_session_hears_the_conductor_before_an_older_peer() {
    authority_is_handed_over_first(Authority::Conductor, true).await;
}

/// `unserved-conductor-attention`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_working_session_hears_the_conductor_before_an_older_peer() {
    authority_is_handed_over_first(Authority::Conductor, false).await;
}

/// `unserved-maintainer-offers`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_parked_session_hears_the_maintainer_before_an_older_peer() {
    authority_is_handed_over_first(Authority::Maintainer, true).await;
}

/// `unserved-maintainer-attention`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_working_session_hears_the_maintainer_before_an_older_peer() {
    authority_is_handed_over_first(Authority::Maintainer, false).await;
}

/// With room for one peer ring, a maintainer's, a conductor's and a lease
/// grant's ring each leave it free: the peer's first message still rings and
/// its second is the one refused, as `cap`.
async fn privileged_rings_are_not_counted(
    configure: impl FnOnce(&mut CoordinationConfig),
    cap: &str,
) {
    let mut s = Scene::new(configure).await;
    s.f.call(
        &s.recipient,
        "update",
        json!({"park_reason": "needs_info", "park_needs": "result", "park_clear_by": "anyone"}),
    )
    .await;
    for reason in ["maintainer_message", "conductor", "lease_grant"] {
        s.f.sql("DELETE FROM coordination_wakes", &[]).await;
        match reason {
            "maintainer_message" => s.authority_writes(Authority::Maintainer).await,
            "conductor" => s.authority_writes(Authority::Conductor).await,
            _ => {
                let lease = json!({"name": "resource", "ttl": 120});
                s.f.call(&s.peer, "lease", lease.clone()).await;
                s.f.call(&s.recipient, "lease", lease).await;
                s.f.call(&s.peer, "release", json!({"name": "resource"}))
                    .await;
            }
        }
        let rung =
            s.f.count(
                "SELECT count(*) FROM coordination_wakes WHERE recipient_agent_id=$1 \
                 AND decision='rung' AND reason=$2",
                &[&s.recipient.id, &reason],
            )
            .await;
        assert_eq!(rung, 1, "{reason} rang the recipient");
        let first = s.f.mail(&s.peer, &s.recipient, false).await;
        assert_eq!(wake(&first), ("rung", "anyone"), "after {reason}: {first}");
        let second = s.f.mail(&s.peer, &s.recipient, false).await;
        assert_eq!(wake(&second), ("capped", cap), "after {reason}: {second}");
    }
}

/// `privileged-peer-hour-budget`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn privileged_rings_leave_the_hourly_peer_allowance() {
    privileged_rings_are_not_counted(|c| c.wake.per_recipient_per_hour = 1, "recipient_hour").await;
}

/// `privileged-peer-night-budget`.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn privileged_rings_leave_the_nightly_allowance() {
    privileged_rings_are_not_counted(|c| c.wake.nightly_total = 1, "nightly").await;
}
