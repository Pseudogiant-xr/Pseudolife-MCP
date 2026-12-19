//! Who the per-prompt conductor reminder reaches: `GET
//! /api/hook/memory-changes?agent=<id>` on a disposable bank, cell by cell
//! from the admission matrix the `hook-conductor-*` w2e scenarios recorded
//! (`rust/daemon/harness/w2e_conductor.py`). Each cell asserts the board's
//! own decision (`conductor_remaining`), which a failed query cannot fake
//! and the hook's 500 ms lookup budget does not touch. One test reads the
//! reminder through the hook's timed lookup, for what a told session reads
//! and where; the refusals before the lookup (no bearer, coordination off, a
//! denied principal, no or a malformed agent id) are read through the hook.
//! Run through `python -m board.boundary --conductor-reminder` (the test
//! PostgreSQL and the offline embedding fixture). Ids are synthetic.
//!
//! The grant rows are inserted directly: they stand for persisted operator
//! grants, including malformed and legacy records no request can mint.

use crate::auth::{EnvTokens, PrincipalStore};
use crate::board::Board;
use crate::config::DaemonEnv;
use crate::http::App;
use crate::service::Service;
use axum::body::Body;
use axum::http::Request;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

/// What a told session reads after the cursor and any note, as recorded.
const TOLD: &str = "Conductor: raw output goes to a subagent; a quiet wake gets one line.\n";
/// The bearer the fixture configures as the single environment token, so
/// the caller is the principal `default`, as in the recording.
const TOKEN: &str = "fixture-token";
/// A lease expiry far ahead (1 January 2100), as recorded. The board compares
/// lease expiries with the real clock; this one and the expired cell's (1,
/// in 1970) are decades from now, far beyond the day of margin a test that
/// reads the real clock keeps, so no clock step changes a decision here.
const FAR: f64 = 4_102_444_800.0;
/// The note a `since` read reports: one lesson, under its own entity.
const LESSON_ENTITY: &str = "conductor reminder fixture";
const LESSON: &str = "Read the board before taking a machine.";

/// One kind of agent: the grant the bank holds for it and whether the
/// reminder reaches it. A new kind of agent is a new cell here and a new
/// test below.
struct Cell {
    kind: &'static str,
    agent: &'static str,
    /// The agent's registered principal; the caller is always `default`.
    principal: &'static str,
    /// Whether the agent row carries a credential hash.
    credential: bool,
    lease: &'static str,
    /// The lease name the grant event names (the lease's own unless the
    /// cell is about a mismatch).
    granted_name: &'static str,
    event: &'static str,
    actor: &'static str,
    /// The lease's fence and the fence the grant event recorded.
    fence: i64,
    recorded_fence: i64,
    expires_at: f64,
    told: bool,
}

/// The recorded matrix (`w2e_conductor.py` `cases`, in order).
static MATRIX: [Cell; 8] = [
    Cell {
        kind: "current operator grant",
        agent: "00000000000000000000000000000001",
        principal: "default",
        credential: true,
        lease: "conductor:sample",
        granted_name: "conductor:sample",
        event: "lease_conductor",
        actor: "operator",
        fence: 7,
        recorded_fence: 7,
        expires_at: FAR,
        told: true,
    },
    Cell {
        kind: "legacy maintainer delegate grant",
        agent: "00000000000000000000000000000002",
        principal: "default",
        credential: true,
        lease: "delegate:sample",
        granted_name: "delegate:sample",
        event: "lease_delegate",
        actor: "maintainer",
        fence: 8,
        recorded_fence: 8,
        expires_at: FAR,
        told: true,
    },
    Cell {
        kind: "another principal's conductor",
        agent: "00000000000000000000000000000003",
        principal: "other",
        credential: true,
        lease: "conductor:foreign",
        granted_name: "conductor:foreign",
        event: "lease_conductor",
        actor: "operator",
        fence: 9,
        recorded_fence: 9,
        expires_at: FAR,
        told: false,
    },
    Cell {
        kind: "expired conductor lease",
        agent: "00000000000000000000000000000004",
        principal: "default",
        credential: true,
        lease: "conductor:expired",
        granted_name: "conductor:expired",
        event: "lease_conductor",
        actor: "operator",
        fence: 10,
        recorded_fence: 10,
        expires_at: 1.0,
        told: false,
    },
    Cell {
        kind: "grant recorded at another fence",
        agent: "00000000000000000000000000000005",
        principal: "default",
        credential: true,
        lease: "conductor:fence",
        granted_name: "conductor:fence",
        event: "lease_conductor",
        actor: "operator",
        fence: 11,
        recorded_fence: 12,
        expires_at: FAR,
        told: false,
    },
    Cell {
        kind: "grant made by an agent, not an operator",
        agent: "00000000000000000000000000000006",
        principal: "default",
        credential: true,
        lease: "conductor:actor",
        granted_name: "conductor:actor",
        event: "lease_conductor",
        actor: "agent",
        fence: 13,
        recorded_fence: 13,
        expires_at: FAR,
        told: false,
    },
    Cell {
        kind: "agent without a credential",
        agent: "00000000000000000000000000000007",
        principal: "default",
        credential: false,
        lease: "conductor:credential",
        granted_name: "conductor:credential",
        event: "lease_conductor",
        actor: "operator",
        fence: 14,
        recorded_fence: 14,
        expires_at: FAR,
        told: false,
    },
    Cell {
        kind: "grant naming another lease",
        agent: "00000000000000000000000000000008",
        principal: "default",
        credential: true,
        lease: "conductor:name",
        granted_name: "delegate:name",
        event: "lease_conductor",
        actor: "operator",
        fence: 15,
        recorded_fence: 15,
        expires_at: FAR,
        told: false,
    },
];

fn cell(kind: &str) -> &'static Cell {
    MATRIX
        .iter()
        .find(|c| c.kind == kind)
        .unwrap_or_else(|| panic!("no matrix cell {kind:?}"))
}

struct Fixture {
    app: Arc<App>,
}

impl Fixture {
    /// A full service on the disposable bank, with the whole matrix seeded.
    /// `configure` changes the coordination config before the board is made.
    async fn new(configure: impl FnOnce(&mut crate::config::CoordinationConfig)) -> Self {
        let dsn = super::super::fixture_dsn::board_dsn();
        let path = PathBuf::from(std::env::var("PL_W2F_BOARD_CONFIG").expect("fixture config"));
        let mut config = crate::config::load(&path).unwrap();
        configure(&mut config.coordination);
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            path.parent().unwrap().to_path_buf(),
            dsn.clone(),
            true,
        ));
        let principals = Arc::new(PrincipalStore::new());
        let board = Arc::new(Board::new(
            service.config.coordination.clone(),
            dsn,
            service.clone(),
            principals.clone(),
        ));
        service.install(&board);
        service.ensure_init().await.unwrap();
        let app = Arc::new(App::new(
            service,
            EnvTokens {
                map: vec![],
                single: Some(TOKEN.into()),
            },
            principals,
            None,
            board,
        ));
        let fixture = Self { app };
        for c in &MATRIX {
            fixture.seed(c).await;
        }
        fixture
    }

    /// The cell's agent, lease and grant event; idempotent, since every
    /// test in the selection shares one bank.
    async fn seed(&self, c: &Cell) {
        let storage = self.app.service.snapshot().storage.unwrap();
        let db = storage.client();
        let credential = c.credential.then_some("fixture-hash");
        db.execute(
            "INSERT INTO coordination_agents \
             (agent_id,principal,credential_hash,created_at,last_activity) \
             VALUES ($1,$2,$3,1700000000,1700000000) ON CONFLICT DO NOTHING",
            &[&c.agent, &c.principal, &credential],
        )
        .await
        .unwrap();
        db.execute(
            "INSERT INTO coordination_leases \
             (name,holder_agent_id,holder_principal,fence,acquired_at,expires_at) \
             VALUES ($1,$2,$3,$4,1700000000,$5) ON CONFLICT DO NOTHING",
            &[&c.lease, &c.agent, &c.principal, &c.fence, &c.expires_at],
        )
        .await
        .unwrap();
        let payload = json!({"name": c.granted_name, "fence": c.recorded_fence}).to_string();
        db.execute(
            "INSERT INTO coordination_events \
             (seq,event,actor,agent_id,payload,created_at,prev_hash,hash) \
             SELECT (SELECT COALESCE(MAX(seq),0)+1 FROM coordination_events),\
             $1,$2,$3,$4,1700000000,'fixture','fixture' \
             WHERE NOT EXISTS (SELECT 1 FROM coordination_events \
             WHERE event=$1 AND actor=$2 AND agent_id=$3 AND payload=$4)",
            &[&c.event, &c.actor, &c.agent, &payload],
        )
        .await
        .unwrap();
    }

    /// One current lesson asserted long before any cursor here, the note a
    /// `since` read reports. A row the service reads only when it starts,
    /// inserted directly because the store path cannot write a status note
    /// here (the board fixture's embedder makes four-dimension vectors, the
    /// bank's are 1024 wide); idempotent like the seed.
    async fn seed_lesson(&self) {
        let storage = self.app.service.snapshot().storage.unwrap();
        storage
            .client()
            .execute(
                "INSERT INTO lessons (entity,attribute,entity_norm,attribute_norm,value,\
                 status,confidence,asserted_at,last_confirmed) \
                 SELECT $1,'lesson',$1,'lesson',$2,'current',0.9,1700000000,1700000000 \
                 WHERE NOT EXISTS (SELECT 1 FROM lessons WHERE entity=$1)",
                &[&LESSON_ENTITY, &LESSON],
            )
            .await
            .unwrap();
    }

    /// The board's own decision for the caller `default`: whether
    /// `conductor_remaining` finds a qualifying grant. It also opens the
    /// board's connection, so a later lookup through the hook does not pay
    /// for that inside its budget.
    async fn granted(&self, agent: &str) -> bool {
        self.app
            .board
            .conductor_remaining("default", agent)
            .await
            .unwrap()
            .is_some()
    }

    /// A read the recording tells, through the hook. A first read of an agent
    /// is an uncached lookup (two indexed queries) inside the hook's 500 ms
    /// budget; one that outran it answers the cursor alone, as a refusal
    /// does. Any other first answer is returned and asserted as it is. After
    /// a cursor-only answer, await that lookup's own result (no sleep or
    /// timeout of the test's own) and read once more, now from the cache,
    /// only if the board granted it; a refusal returns the first answer.
    /// So the one answer not asserted is a cursor-only first read the board
    /// granted, and whether a grant on an uncached lookup reaches the hook in
    /// time is pinned by the cache's own tests in `conductor.rs`
    /// (`poisoned_cache_does_not_break_later_hooks`,
    /// `panicking_fetch_releases_the_inflight_slot`,
    /// `failures_retry_and_negative_answers_cache`).
    async fn told_read(&self, query: &str, agent: &str) -> String {
        let body = self.changes(query, true).await;
        if !after_cursor(&body).is_empty() {
            return body;
        }
        let key = ("default".to_string(), agent.to_string());
        let pending = {
            let state = self.app.board.conductor.lock();
            match state.inflight.get(&key) {
                Some(rx) => Err(rx.clone()),
                None => Ok(state.hits.get(&key).is_some_and(|(_, granted)| *granted)),
            }
        };
        let granted = match pending {
            Ok(granted) => granted,
            Err(mut rx) => rx
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|answer| *answer)
                .is_some_and(|(_, granted)| granted),
        };
        if granted {
            self.changes(query, true).await
        } else {
            body
        }
    }

    /// The hook's body for `?query`, with or without the bearer.
    async fn changes(&self, query: &str, bearer: bool) -> String {
        let mut request = Request::builder()
            .method("GET")
            .uri(format!("/api/hook/memory-changes?{query}"));
        if bearer {
            request = request.header("authorization", format!("Bearer {TOKEN}"));
        }
        let response = crate::http::handle(
            axum::extract::State(self.app.clone()),
            request.body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(response.status().as_u16(), 200, "{query}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    }
}

/// The body after its first line, which must be a six-decimal cursor.
fn after_cursor(body: &str) -> &str {
    let (cursor, rest) = body
        .split_once('\n')
        .unwrap_or_else(|| panic!("no cursor line in {body:?}"));
    let (whole, fraction) = cursor
        .split_once('.')
        .unwrap_or_else(|| panic!("cursor {cursor:?} in {body:?}"));
    assert!(
        !whole.is_empty()
            && whole.bytes().all(|b| b.is_ascii_digit())
            && fraction.len() == 6
            && fraction.bytes().all(|b| b.is_ascii_digit()),
        "cursor {cursor:?} in {body:?}"
    );
    rest
}

/// One cell: the board's decision for that kind of agent.
async fn decide(kind: &str) {
    let c = cell(kind);
    let f = Fixture::new(|_| {}).await;
    assert_eq!(
        f.granted(c.agent).await,
        c.told,
        "{kind}: whether the reminder reaches it"
    );
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn the_current_operator_grant_is_told() {
    decide("current operator grant").await;
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn a_legacy_maintainer_delegate_grant_is_told() {
    decide("legacy maintainer delegate grant").await;
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn another_principals_conductor_is_not_told() {
    decide("another principal's conductor").await;
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn an_expired_conductor_lease_is_not_told() {
    decide("expired conductor lease").await;
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn a_grant_recorded_at_another_fence_is_not_told() {
    decide("grant recorded at another fence").await;
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn a_grant_made_by_an_agent_is_not_told() {
    decide("grant made by an agent, not an operator").await;
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn an_agent_without_a_credential_is_not_told() {
    decide("agent without a credential").await;
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn a_grant_naming_another_lease_is_not_told() {
    decide("grant naming another lease").await;
}

/// An unregistered agent id is no conductor; with no agent id or a
/// malformed one the hook answers the cursor and nothing after it, without
/// a lookup.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn no_agent_a_malformed_agent_and_an_unknown_agent_are_not_told() {
    let f = Fixture::new(|_| {}).await;
    assert!(!f.granted("ffffffffffffffffffffffffffffffff").await);
    for query in ["", "agent=malformed"] {
        assert_eq!(after_cursor(&f.changes(query, true).await), "", "{query:?}");
    }
}

/// The one test on the hook's timed lookup: what a told session reads, and
/// where, as recorded: with no `since`, the reminder follows the cursor;
/// with `since=1`, it follows the note, last; with `since` at the cursor that
/// answer returned, nothing is new and it follows the cursor alone. The note
/// is a lesson the service reads when it starts, so a first service on its
/// own runtime seeds it and a second, as after a restart, reads it.
/// Then every kind of agent the recording tells reads the line, and every
/// id it does not tell reads nothing, each through the same lookup. Kept
/// from flaking on a slow runner: each told kind's first read is an uncached
/// lookup inside the hook's 500 ms budget, so `told_read` tells a lookup
/// that outran it from a refusal by awaiting the lookup's own result; the
/// current conductor's later reads come from the 60 s lookup cache. A
/// refused id whose lookup outran the budget still reads nothing, the
/// answer a caller relies on.
#[test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
fn a_told_conductor_reads_the_reminder_after_the_cursor_and_the_note() {
    runtime().block_on(async { Fixture::new(|_| {}).await.seed_lesson().await });
    runtime().block_on(async {
        let f = Fixture::new(|_| {}).await;
        let conductor = cell("current operator grant").agent;
        assert!(f.granted(conductor).await);
        let body = f.told_read(&format!("agent={conductor}"), conductor).await;
        assert_eq!(after_cursor(&body), TOLD, "{body:?}");
        let body = f.changes(&format!("agent={conductor}&since=1"), true).await;
        let noted = after_cursor(&body)
            .strip_suffix(TOLD)
            .unwrap_or_else(|| panic!("the reminder is not last: {body:?}"));
        assert!(
            noted.starts_with("Memory changed since your last turn:\n")
                && noted.contains(LESSON)
                && noted.ends_with('\n'),
            "the note precedes the reminder, which is a line of its own: {body:?}"
        );
        assert_eq!(body.matches(TOLD).count(), 1, "{body:?}");
        let cursor = body.split_once('\n').unwrap().0;
        let body = f
            .changes(&format!("agent={conductor}&since={cursor}"), true)
            .await;
        assert_eq!(after_cursor(&body), TOLD, "nothing new since {cursor}");
        // Every other kind of agent the recording tells reads the same line.
        for c in MATRIX.iter().filter(|c| c.told) {
            let body = f.told_read(&format!("agent={}", c.agent), c.agent).await;
            assert_eq!(
                after_cursor(&body),
                TOLD,
                "{}: what the hook tells it",
                c.kind
            );
        }
        // The other direction through the same lookup: every well-formed id
        // the recording does not tell (the refused cells and an unknown id)
        // reads the cursor and nothing after it. A lookup that outran its
        // budget would also answer nothing, which is the refusal a caller
        // relies on; whether the board refuses them is the cells' own tests.
        let refused = MATRIX.iter().filter(|c| !c.told).map(|c| (c.kind, c.agent));
        for (kind, agent) in refused.chain([("unknown id", "ffffffffffffffffffffffffffffffff")]) {
            let body = f.changes(&format!("agent={agent}"), true).await;
            assert_eq!(after_cursor(&body), "", "{kind}: what the hook tells it");
        }
    });
}

/// A fresh runtime, so a service and its tasks end with it.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// A caller without a bearer gets the empty body, no cursor and no reminder,
/// for an agent the board's decision tells.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn an_unauthenticated_caller_is_not_told() {
    let f = Fixture::new(|_| {}).await;
    let conductor = cell("current operator grant").agent;
    assert!(f.granted(conductor).await, "the grant itself holds");
    assert_eq!(f.changes(&format!("agent={conductor}"), false).await, "");
}

/// Coordination switched off in config: the cursor and nothing after it,
/// though the board still finds the grant. One service per test: two on one
/// bank would contend for its writer seat.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn coordination_disabled_tells_no_one() {
    let conductor = cell("current operator grant").agent;
    let off = Fixture::new(|c| c.enabled = false).await;
    assert!(off.granted(conductor).await, "the grant itself still holds");
    let body = off.changes(&format!("agent={conductor}"), true).await;
    assert_eq!(after_cursor(&body), "");
}

/// A caller whose principal the board does not admit: the cursor and
/// nothing after it, though the board still finds the grant.
#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --conductor-reminder"]
async fn a_principal_the_board_denies_is_not_told() {
    let conductor = cell("current operator grant").agent;
    let denied = Fixture::new(|c| c.allowed_principals = vec!["other".into()]).await;
    assert!(
        denied.granted(conductor).await,
        "the grant itself still holds"
    );
    let body = denied.changes(&format!("agent={conductor}"), true).await;
    assert_eq!(after_cursor(&body), "");
}
