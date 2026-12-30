//! When a session's mail carries the conductor's authority, through
//! `dispatch` on a disposable bank: every condition of the grant check
//! (`board::wake` `conductor_authority`), each with a near miss that fails
//! exactly that condition, the leases a session may not claim for itself,
//! and the daemon's own grant (`roles::role`) read back by the same check.
//! Run through `python -m board.boundary --conductor-authority` (the test
//! PostgreSQL and the offline embedding fixture, since a send waits for the
//! full service). Ids and projects are synthetic.
//!
//! The module sits under `maintainer_ops` because `roles::role`, the
//! daemon's writer of a grant, is visible only here.
//!
//! Expected values come from the documented contract, not from the code:
//! `docs/guide/configuration.md` "Reopening a done park" (the conductor of
//! the recipient's own non-empty project, a live grant, `reason:
//! conductor`, a done park rung without `urgent`), its conductor budget
//! paragraph (a live lease with a matching operator or maintainer grant
//! record for its current fence), `lease conductor` and the reserved names
//! (`reserved_lease`), the one-role rule (`already_conductor`) and the
//! rename notes, and the retired board scenarios
//! (`harness/board/conductor_wake.py`, `ConductorLegacy` in
//! `harness/board/scenarios.py`, both at `d473cac44`), whose receipts
//! these tests repeat: a conductor's mail is `rung` with `conductor`,
//! anyone else's ordinary mail to a park waiting on the maintainer is
//! `withheld` with `need_not_cleared`.
//!
//! Each near miss is seeded as the passing grant with one field changed,
//! and where the order allows, the same test then supplies the missing
//! condition and shows the mail ring, so a green near miss cannot come from
//! a broken setup.
//!
//! Grants are seeded as rows (a lease and its audit record) because they
//! stand for the operator's host command, which writes them outside the
//! daemon, and for records no request can mint. The records go through the
//! daemon's own audit-chain writer.

use crate::board::Board;
use crate::board::lease::{CONDUCTOR_EVENT, CONDUCTOR_PREFIX, COORDINATOR_PREFIX};
use crate::board::store::{Event, append, now};
use crate::config::DaemonEnv;
use crate::service::Service;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

type Headers = HashMap<String, String>;

/// Every session here is registered under this principal, which is not a
/// maintainer principal, so no mail here carries the maintainer's own
/// authority.
const PRINCIPAL: &str = "alice";
/// A lease, listener or park deadline far ahead (1 January 2100). The board
/// compares these with the real clock; this one, and the expired lease's
/// (1, in 1970), are decades from now, far beyond the day of margin a test
/// that reads the real clock keeps, so no clock step changes a decision.
const FAR: f64 = 4_102_444_800.0;
/// The expired lease's expiry (1970).
const LONG_AGO: f64 = 1.0;
/// When a seeded hold was taken (November 2023); the check never reads it.
const ACQUIRED: f64 = 1_700_000_000.0;
/// The legacy name of the conductor's lease and grant record (before the
/// rename of 31 October 2026).
const LEGACY_PREFIX: &str = "delegate:";
const LEGACY_EVENT: &str = "lease_delegate";
/// The daemon's grant hold: the longest it allows (7 days), so its expiry
/// keeps the day of margin from the real clock.
const SEVEN_DAYS: i64 = 7 * 86400;

/// What the recipient's park waits on: only the maintainer or its conductor
/// rings it without `clears` or `urgent` (`ConductorWake`'s setup).
const NEEDS: &str = "maintainer approval";

const RUNG: (&str, &str) = ("rung", "conductor");
const WITHHELD: (&str, &str) = ("withheld", "need_not_cleared");

fn params(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// A session's board address: its agent id and the headers it sends with.
struct Session {
    id: String,
    headers: Headers,
}

/// One grant as rows: a hold of `lease` by `holder`, and unless `event` is
/// None, its audit record. `Seed::passing` meets every condition; each near
/// miss below is that seed with exactly one field changed.
struct Seed {
    lease: String,
    holder: String,
    expires_at: f64,
    /// The record's event name, or None for a hold with no record.
    event: Option<&'static str>,
    /// Who wrote the record.
    actor: &'static str,
    /// The session the record names (its `agent_id`).
    names_agent: String,
    /// The lease the record names (its payload's `name`).
    names_lease: String,
}

impl Seed {
    /// The operator's grant of `lease` to `holder`, recorded for the fence
    /// the hold takes.
    fn passing(lease: &str, holder: &Session) -> Self {
        Self {
            lease: lease.into(),
            holder: holder.id.clone(),
            expires_at: FAR,
            event: Some(CONDUCTOR_EVENT),
            actor: "operator",
            names_agent: holder.id.clone(),
            names_lease: lease.into(),
        }
    }
}

struct Fixture {
    service: Arc<Service>,
    board: Board,
}

impl Fixture {
    async fn new() -> Self {
        let dsn = crate::board::fixture_dsn::board_dsn();
        let path = PathBuf::from(std::env::var("PL_W2F_BOARD_CONFIG").expect("fixture config"));
        let mut config = crate::config::load(&path).unwrap();
        config.coordination.allowed_principals = vec![PRINCIPAL.into()];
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
        service.ensure_init().await.unwrap();
        Self { service, board }
    }

    async fn call(&self, action: &str, p: Value, h: &Headers) -> Value {
        self.board
            .dispatch(action, params(p), h, PRINCIPAL)
            .await
            .unwrap_or_else(|e| panic!("{action}: {e:?}"))
    }

    /// The refusal's public code for an action the board must refuse.
    async fn refused(&self, action: &str, p: Value, h: &Headers) -> String {
        match self.board.dispatch(action, params(p), h, PRINCIPAL).await {
            Ok(answer) => panic!("{action} was not refused: {answer}"),
            Err(e) => e.public().code,
        }
    }

    async fn sql(&self, statement: &str, args: &[&(dyn tokio_postgres::types::ToSql + Sync)]) {
        let storage = self.service.snapshot().storage.unwrap();
        storage.client().execute(statement, args).await.unwrap();
    }

    async fn session(&self, label: &str, project: &str) -> Session {
        let r = self
            .call(
                "register",
                json!({"label": label, "project": project}),
                &HashMap::new(),
            )
            .await;
        let id = r["agent_id"].as_str().unwrap().to_string();
        let mut headers = HashMap::new();
        headers.insert("x-pl-agent".into(), id.clone());
        headers.insert(
            "x-pl-agent-key".into(),
            r["credential"].as_str().unwrap().into(),
        );
        Session { id, headers }
    }

    /// A session in `project` with a live wake listener, parked waiting on
    /// the maintainer: a conductor's mail rings it, other ordinary mail is
    /// withheld. Its attachment and park last until `FAR`.
    async fn recipient(&self, project: &str) -> Session {
        let s = self.session("recipient", project).await;
        self.call(
            "attach",
            json!({"attachment_id": s.id, "wake_enabled": true}),
            &s.headers,
        )
        .await;
        self.sql(
            "UPDATE coordination_agents SET lease_until=$1 WHERE agent_id=$2",
            &[&FAR, &s.id],
        )
        .await;
        self.park(
            &s,
            json!({"park_reason": "needs_approval", "park_needs": NEEDS,
                              "park_clear_by": "maintainer"}),
        )
        .await;
        s
    }

    async fn park(&self, s: &Session, park: Value) {
        self.call("update", park, &s.headers).await;
        self.sql(
            "UPDATE coordination_agents SET park_expires=$1 WHERE agent_id=$2",
            &[&FAR, &s.id],
        )
        .await;
    }

    /// Ordinary mail from `from` to `to`: its receipt's decision and reason.
    async fn mail(&self, from: &Session, to: &Session) -> (String, String) {
        self.mail_with(from, to, false).await.0
    }

    async fn mail_with(
        &self,
        from: &Session,
        to: &Session,
        urgent: bool,
    ) -> ((String, String), Value) {
        let sent = self
            .call(
                "send",
                json!({"to": to.id, "text": "conductor authority proof",
                       "request_id": uuid::Uuid::new_v4().simple().to_string(),
                       "urgent": urgent}),
                &from.headers,
            )
            .await;
        let wake = sent["wake"].clone();
        let pair = (
            wake["decision"].as_str().unwrap_or_default().to_string(),
            wake["reason"].as_str().unwrap_or_default().to_string(),
        );
        (pair, wake)
    }

    /// Write `seed`: the hold, with a fresh fence, then its record for that
    /// fence. Returns the fence.
    async fn seed(&self, seed: &Seed) -> i64 {
        let fence = self.hold(&seed.lease, &seed.holder, seed.expires_at).await;
        if let Some(event) = seed.event {
            self.record(
                event,
                seed.actor,
                &seed.names_agent,
                &seed.names_lease,
                fence,
            )
            .await;
        }
        fence
    }

    /// Place `holder`'s hold of `name` at a new fence, as the operator's
    /// grant does (replacing any holder). Returns the fence.
    async fn hold(&self, name: &str, holder: &str, expires_at: f64) -> i64 {
        let mut conn = self.board.conn.lock().await;
        let client = conn.client().await.unwrap();
        let row = client
            .query_one(
                "INSERT INTO coordination_leases \
                 (name,holder_agent_id,holder_principal,purpose,fence,acquired_at,expires_at) \
                 VALUES ($1,$2,$3,'granted by the operator',\
                 nextval('coordination_lease_fence'),$4,$5) \
                 ON CONFLICT (name) DO UPDATE SET holder_agent_id=EXCLUDED.holder_agent_id,\
                 holder_principal=EXCLUDED.holder_principal,purpose=EXCLUDED.purpose,\
                 fence=EXCLUDED.fence,acquired_at=EXCLUDED.acquired_at,\
                 expires_at=EXCLUDED.expires_at,expect=NULL,expected_end=NULL,freed_at=NULL \
                 RETURNING fence",
                &[&name, &holder, &PRINCIPAL, &ACQUIRED, &expires_at],
            )
            .await
            .unwrap();
        row.get(0)
    }

    /// Append a grant record through the daemon's audit-chain writer, in
    /// the shape the operator's `lease conductor` writes it.
    async fn record(&self, event: &str, actor: &str, agent: &str, name: &str, fence: i64) {
        let mut conn = self.board.conn.lock().await;
        let client = conn.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        let payload = json!({"fence": fence, "hold": SEVEN_DAYS, "name": name, "replaced": null});
        append(
            &tx,
            vec![Event::new(event, &payload).actor(actor).agent(agent)],
            now(),
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// Move the hold of `name` to a new fence, as a later grant or renewal
    /// would, leaving its holder and every record as they were.
    async fn move_fence(&self, name: &str) {
        self.sql(
            "UPDATE coordination_leases SET fence=nextval('coordination_lease_fence') \
             WHERE name=$1",
            &[&name],
        )
        .await;
    }

    /// The daemon's own role change (`roles::role`, which the Console's
    /// signed `/api/maintainer/role` runs once the passkey assertion
    /// verifies), with the holders the challenge signs read the way it reads
    /// them, committed.
    async fn role(&self, purpose: &str, project: &str, agent: Option<&Session>) -> Value {
        let mut conn = self.board.conn.lock().await;
        let client = conn.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        let conductor = format!("{CONDUCTOR_PREFIX}{project}");
        let coordinator = format!("{COORDINATOR_PREFIX}{project}");
        let mut fields = params(json!({"purpose": purpose, "project": project}));
        fields.insert(
            "holder".into(),
            super::role_holder(&tx, &conductor, now()).await.unwrap(),
        );
        if let Some(agent) = agent {
            fields.insert(
                "other_holder".into(),
                super::role_holder(&tx, &coordinator, now()).await.unwrap(),
            );
            fields.insert("agent_id".into(), json!(agent.id));
            fields.insert("hold".into(), json!(SEVEN_DAYS));
        }
        let out = super::roles::role(&self.board.store, &tx, &fields)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        out
    }
}

fn pair((decision, reason): (&str, &str)) -> (String, String) {
    (decision.to_string(), reason.to_string())
}

// ── M1: the conditions of the grant check ──────────────────────────────────

/// The passing grant: the operator's record for the hold's current fence
/// gives the holder's ordinary mail the conductor's authority in its own
/// project, while a peer's identical mail is withheld; on a done park the
/// conductor's ordinary mail still rings and reopens it, a peer's does not.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn an_operator_grant_for_the_current_fence_gives_the_conductors_authority() {
    let f = Fixture::new().await;
    let project = "s10-passing";
    let conductor = f.session("conductor", project).await;
    let peer = f.session("peer", project).await;
    let recipient = f.recipient(project).await;
    f.seed(&Seed::passing(
        &format!("{CONDUCTOR_PREFIX}{project}"),
        &conductor,
    ))
    .await;

    assert_eq!(f.mail(&peer, &recipient).await, pair(WITHHELD));
    assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG));

    f.park(&recipient, json!({"park_reason": "done"})).await;
    assert_eq!(
        f.mail(&peer, &recipient).await,
        pair(("not_needed", "parked_done"))
    );
    let (got, wake) = f.mail_with(&conductor, &recipient, false).await;
    assert_eq!(got, pair(RUNG), "{wake}");
    assert_eq!(wake["reopened"], json!(true), "{wake}");
}

/// Condition 1, the recipient's own project (the riskiest pair's second
/// half): the same grant gives nothing to mail for a session in another
/// project. The conductor is registered once in the granted project and
/// once in the other one, so what decides is the lease's project alone:
/// neither the sender's own project nor the two together.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_conductor_of_another_project_has_no_authority_over_the_recipient() {
    let f = Fixture::new().await;
    for (granted, elsewhere, registered_in_granted) in [
        ("s10-project-granted-a", "s10-project-other-a", true),
        ("s10-project-granted-b", "s10-project-other-b", false),
    ] {
        let home = if registered_in_granted {
            granted
        } else {
            elsewhere
        };
        let conductor = f.session("conductor", home).await;
        let own = f.recipient(granted).await;
        let other = f.recipient(elsewhere).await;
        f.seed(&Seed::passing(
            &format!("{CONDUCTOR_PREFIX}{granted}"),
            &conductor,
        ))
        .await;

        assert_eq!(f.mail(&conductor, &own).await, pair(RUNG), "from {home}");
        assert_eq!(
            f.mail(&conductor, &other).await,
            pair(WITHHELD),
            "from {home}"
        );
    }
}

/// Condition 1, a non-empty project: a recipient with no project has no
/// conductor, even for a sender holding a granted lease named for the empty
/// project (`conductor:`), which is the lease the check would otherwise
/// look for.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_recipient_without_a_project_has_no_conductor() {
    let f = Fixture::new().await;
    let project = "s10-empty-control";
    let conductor = f.session("conductor", project).await;
    let control = f.recipient(project).await;
    let projectless = f.recipient("").await;
    f.seed(&Seed::passing(
        &format!("{CONDUCTOR_PREFIX}{project}"),
        &conductor,
    ))
    .await;
    f.seed(&Seed::passing(CONDUCTOR_PREFIX, &conductor)).await;

    assert_eq!(f.mail(&conductor, &control).await, pair(RUNG));
    assert_eq!(f.mail(&conductor, &projectless).await, pair(WITHHELD));
}

/// Condition 2, the sender holds the lease: once the role is granted to
/// another session, the previous holder's own record (for its old fence)
/// gives it nothing, and the new holder rings. A record naming the previous
/// holder for the lease's current fence, which fails only this condition,
/// gives it nothing either.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn the_previous_holder_loses_the_authority_when_the_role_moves() {
    let f = Fixture::new().await;
    let project = "s10-holder";
    let lease = format!("{CONDUCTOR_PREFIX}{project}");
    let first = f.session("first conductor", project).await;
    let second = f.session("second conductor", project).await;
    let recipient = f.recipient(project).await;

    f.seed(&Seed::passing(&lease, &first)).await;
    assert_eq!(f.mail(&first, &recipient).await, pair(RUNG));

    let fence = f.seed(&Seed::passing(&lease, &second)).await;
    assert_eq!(f.mail(&first, &recipient).await, pair(WITHHELD));
    assert_eq!(f.mail(&second, &recipient).await, pair(RUNG));

    f.record(CONDUCTOR_EVENT, "operator", &first.id, &lease, fence)
        .await;
    assert_eq!(f.mail(&first, &recipient).await, pair(WITHHELD));
    assert_eq!(f.mail(&second, &recipient).await, pair(RUNG));
}

/// Condition 3, the lease has not expired.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn an_expired_hold_gives_no_authority() {
    let f = Fixture::new().await;
    let project = "s10-expired";
    let lease = format!("{CONDUCTOR_PREFIX}{project}");
    let conductor = f.session("conductor", project).await;
    let recipient = f.recipient(project).await;

    f.seed(&Seed {
        expires_at: LONG_AGO,
        ..Seed::passing(&lease, &conductor)
    })
    .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(WITHHELD));

    f.seed(&Seed::passing(&lease, &conductor)).await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG));
}

/// Condition 4, a grant record exists: a hold with no record is not a
/// grant (a session cannot take the lease itself, but a hold can exist
/// without the operator, as one a session took before the name was
/// reserved).
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_hold_without_a_grant_record_gives_no_authority() {
    let f = Fixture::new().await;
    let project = "s10-no-record";
    let lease = format!("{CONDUCTOR_PREFIX}{project}");
    let conductor = f.session("conductor", project).await;
    let recipient = f.recipient(project).await;

    let fence = f
        .seed(&Seed {
            event: None,
            ..Seed::passing(&lease, &conductor)
        })
        .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(WITHHELD));

    f.record(CONDUCTOR_EVENT, "operator", &conductor.id, &lease, fence)
        .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG));
}

/// Condition 4, the record is a grant: the operator's record of the
/// coordinator's assignment (`lease_assign`), otherwise identical, is not.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_record_under_an_event_that_is_not_a_grant_gives_no_authority() {
    let f = Fixture::new().await;
    let project = "s10-event";
    let lease = format!("{CONDUCTOR_PREFIX}{project}");
    let conductor = f.session("conductor", project).await;
    let recipient = f.recipient(project).await;

    let fence = f
        .seed(&Seed {
            event: Some("lease_assign"),
            ..Seed::passing(&lease, &conductor)
        })
        .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(WITHHELD));

    f.record(CONDUCTOR_EVENT, "operator", &conductor.id, &lease, fence)
        .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG));
}

/// Condition 5, the record's actor is the operator or the maintainer: a
/// record an agent wrote is not a grant, nor is one the daemon wrote (the
/// actor of its own lease bookkeeping).
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_grant_record_written_by_an_agent_gives_no_authority() {
    let f = Fixture::new().await;
    for (project, actor) in [("s10-actor-agent", "agent"), ("s10-actor-daemon", "daemon")] {
        let lease = format!("{CONDUCTOR_PREFIX}{project}");
        let conductor = f.session("conductor", project).await;
        let recipient = f.recipient(project).await;

        let fence = f
            .seed(&Seed {
                actor,
                ..Seed::passing(&lease, &conductor)
            })
            .await;
        assert_eq!(
            f.mail(&conductor, &recipient).await,
            pair(WITHHELD),
            "{actor}"
        );

        f.record(CONDUCTOR_EVENT, "operator", &conductor.id, &lease, fence)
            .await;
        assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG), "{actor}");
    }
}

/// Condition 6, the record names the sender: a grant of this lease and
/// fence to another session gives the holder nothing.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_grant_record_naming_another_session_gives_the_holder_no_authority() {
    let f = Fixture::new().await;
    let project = "s10-agent";
    let lease = format!("{CONDUCTOR_PREFIX}{project}");
    let conductor = f.session("conductor", project).await;
    let named = f.session("named session", project).await;
    let recipient = f.recipient(project).await;

    let fence = f
        .seed(&Seed {
            names_agent: named.id.clone(),
            ..Seed::passing(&lease, &conductor)
        })
        .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(WITHHELD));

    f.record(CONDUCTOR_EVENT, "operator", &conductor.id, &lease, fence)
        .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG));
}

/// Condition 7, the record names this lease: a hold under the current name
/// whose record names the old one is not proven by it, whether the record
/// is under the current event name or the old one (`ConductorLegacy`'s
/// "record names another lease").
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_current_hold_whose_record_names_the_old_lease_gives_no_authority() {
    let f = Fixture::new().await;
    for (project, event) in [
        ("s10-name-current-event", CONDUCTOR_EVENT),
        ("s10-name-legacy-event", LEGACY_EVENT),
    ] {
        let lease = format!("{CONDUCTOR_PREFIX}{project}");
        let conductor = f.session("conductor", project).await;
        let recipient = f.recipient(project).await;

        let fence = f
            .seed(&Seed {
                event: Some(event),
                names_lease: format!("{LEGACY_PREFIX}{project}"),
                ..Seed::passing(&lease, &conductor)
            })
            .await;
        assert_eq!(
            f.mail(&conductor, &recipient).await,
            pair(WITHHELD),
            "{event}"
        );

        f.record(CONDUCTOR_EVENT, "operator", &conductor.id, &lease, fence)
            .await;
        assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG), "{event}");
    }
}

/// Condition 8, the record's fence is the lease's current fence (the
/// riskiest pair's first half): the same session and the same record give
/// nothing once the lease's fence has moved.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_grant_record_for_an_earlier_fence_gives_no_authority() {
    let f = Fixture::new().await;
    let project = "s10-fence";
    let lease = format!("{CONDUCTOR_PREFIX}{project}");
    let conductor = f.session("conductor", project).await;
    let recipient = f.recipient(project).await;

    f.seed(&Seed::passing(&lease, &conductor)).await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG));

    f.move_fence(&lease).await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(WITHHELD));
}

/// Condition 9, the rename of 31 October 2026: a hold under the old lease
/// name with its old-named record keeps the authority, for ordinary mail
/// and for urgent mail to a done park (`ConductorLegacy`).
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn an_old_named_hold_with_its_old_named_record_keeps_the_authority() {
    let f = Fixture::new().await;
    let project = "s10-legacy";
    let lease = format!("{LEGACY_PREFIX}{project}");
    let conductor = f.session("conductor", project).await;
    let recipient = f.recipient(project).await;

    f.seed(&Seed {
        event: Some(LEGACY_EVENT),
        ..Seed::passing(&lease, &conductor)
    })
    .await;
    assert_eq!(f.mail(&conductor, &recipient).await, pair(RUNG));

    f.park(&recipient, json!({"park_reason": "done"})).await;
    let (got, wake) = f.mail_with(&conductor, &recipient, true).await;
    assert_eq!(got, pair(RUNG), "{wake}");
    assert_eq!(wake["reopened"], json!(true), "{wake}");
}

// ── M2: the leases a session may not claim ─────────────────────────────────

/// A session's own claim of the conductor's lease, under its current or an
/// earlier name, is refused `reserved_lease`: on the project's first claim,
/// while no one holds it, and again once the operator has granted it to
/// another session, the granted conductor's renewal of its own included;
/// an ordinary name beside them is granted.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn a_session_cannot_claim_the_conductors_lease() {
    let f = Fixture::new().await;
    let project = "s10-reserved";
    let session = f.session("claimant", project).await;
    let conductor = f.session("conductor", project).await;
    let lease = format!("{CONDUCTOR_PREFIX}{project}");
    // The claimant's own project and one no session is in: the refusal goes
    // by the name alone.
    let names: Vec<String> = [project, "s10-reserved-unrelated"]
        .iter()
        .flat_map(|p| {
            [CONDUCTOR_PREFIX, LEGACY_PREFIX, "designated:"].map(|prefix| format!("{prefix}{p}"))
        })
        .collect();

    for name in &names {
        assert_eq!(
            f.refused("lease", json!({"name": name, "ttl": 60}), &session.headers)
                .await,
            "reserved_lease",
            "first claim of {name}"
        );
    }

    f.seed(&Seed::passing(&lease, &conductor)).await;
    for name in &names {
        assert_eq!(
            f.refused("lease", json!({"name": name, "ttl": 60}), &session.headers)
                .await,
            "reserved_lease",
            "{name} after {lease} is granted"
        );
    }
    assert_eq!(
        f.refused(
            "lease",
            json!({"name": lease, "ttl": 60}),
            &conductor.headers
        )
        .await,
        "reserved_lease",
        "the conductor's own renewal"
    );

    let ordinary = f
        .call(
            "lease",
            json!({"name": format!("conductor-notes:{project}"), "ttl": 60}),
            &session.headers,
        )
        .await;
    assert_eq!(ordinary["state"], json!("held"), "{ordinary}");
}

/// One role: the conductor's claim of its project's coordinator lease is
/// refused `already_conductor`, under either of the conductor's names
/// (`ConductorLegacy`), while a session that is not the conductor takes it.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn the_conductor_cannot_also_take_the_coordinator_lease() {
    let f = Fixture::new().await;
    for (project, prefix, event) in [
        ("s10-one-role", CONDUCTOR_PREFIX, CONDUCTOR_EVENT),
        ("s10-one-role-legacy", LEGACY_PREFIX, LEGACY_EVENT),
    ] {
        let conductor = f.session("conductor", project).await;
        let peer = f.session("peer", project).await;
        f.seed(&Seed {
            event: Some(event),
            ..Seed::passing(&format!("{prefix}{project}"), &conductor)
        })
        .await;
        let coordinator = json!({"name": format!("{COORDINATOR_PREFIX}{project}"), "ttl": 60});

        assert_eq!(
            f.refused("lease", coordinator.clone(), &conductor.headers)
                .await,
            "already_conductor",
            "{prefix}"
        );
        let taken = f.call("lease", coordinator, &peer.headers).await;
        assert_eq!(taken["state"], json!("held"), "{prefix}: {taken}");
    }
}

// ── M3: the daemon's own grant, read back by the check ─────────────────────

/// The writer and the reader agree: the maintainer's grant through the
/// daemon's role operation makes the grantee the conductor, a second grant
/// moves the authority to the new grantee, and revoking it leaves none.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-authority"]
async fn the_daemons_own_grant_is_what_the_check_accepts() {
    let f = Fixture::new().await;
    let project = "s10-writer";
    let first = f.session("first conductor", project).await;
    let second = f.session("second conductor", project).await;
    let recipient = f.recipient(project).await;

    assert_eq!(f.mail(&first, &recipient).await, pair(WITHHELD));
    let granted = f.role("grant-conductor", project, Some(&first)).await;
    assert_eq!(granted["agent_id"], json!(first.id), "{granted}");
    assert_eq!(f.mail(&first, &recipient).await, pair(RUNG));

    f.role("grant-conductor", project, Some(&second)).await;
    assert_eq!(f.mail(&first, &recipient).await, pair(WITHHELD));
    assert_eq!(f.mail(&second, &recipient).await, pair(RUNG));

    let revoked = f.role("revoke-conductor", project, None).await;
    assert_eq!(revoked["broken"], json!(true), "{revoked}");
    assert_eq!(f.mail(&second, &recipient).await, pair(WITHHELD));
}
