//! What the board does after an interruption, and what it does in the
//! maintainer's name, on a disposable bank: who a lease passes to when a
//! session misses its turn (`leases`), which ring a listening session is
//! handed first and whose allowance it spends (`wakes`), and the actions the
//! maintainer signs with a passkey (`signed_actions`). Each test names the
//! retired harness scenario it replaces (#2547); the scenarios stand at
//! `feb45ef00` under `rust/daemon/harness/board/`. Run through `python -m
//! board.boundary --lease-recovery`, `--wake-order` and `--signed-actions`
//! (the test PostgreSQL and the offline embedding fixture, since a send
//! waits for the full service).
//!
//! `mail` borrows the fixture for ordinary mail between sessions. What this
//! page says of scenarios, sources and routes is about the other three; it
//! has a page of its own.
//!
//! Expected values come from the documented contract, not from the code:
//! CHANGELOG.md "Lease queues recover missed turns", "Conductor mail reaches
//! parked sessions", "a retried passkey-signed request no longer flags the
//! key as cloned" and "sign in to the Console with your passkey" (a cancelled
//! key's sign-ins end with it); `docs/guide/configuration.md` "Maintainer messages
//! and roles from the Console"; `docs/specs/2026-11-02-coordination-roles-guards-onboarding.md`
//! F1 to F3 and Q1; `docs/superpowers/specs/2026-10-02-maintainer-wake-design.md`
//! and `2026-10-04-board-roles-passkey.md`; and the board limits of
//! `rust/daemon/spec.md` BS6 to BS8. Two refusals stood only in #2547 and the
//! retired scenarios when these tests were written, and #2568 adds them to the
//! guide: a revoked passkey enrolled again, and an approval whose signer was
//! revoked since.
//!
//! Board calls go through `dispatch`; the maintainer's go through the HTTP
//! routes, signed by a software passkey ([`Passkey`]), so the challenge, its
//! MAC, the nonce, the signature and the counter are all the daemon's own.
//! Time passes by moving the board's stored times back ([`Fixture::age`]):
//! no test sleeps. Every selection's tests share one bank, one at a time, so
//! [`Fixture::new`] clears what an earlier test could leave in the way.

mod leases;
mod mail;
mod signed_actions;
mod wakes;

use super::Board;
use super::store::now;
use crate::auth::{EnvTokens, PrincipalStore};
use crate::config::{CoordinationConfig, DaemonEnv};
use crate::http::App;
use crate::service::Service;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_postgres::types::ToSql;

/// The bearer the fixture configures, whose principal is `default`.
const TOKEN: &str = "fixture-token";
const CALLER: &str = "default";
const RP_ID: &str = "console.example.com";
const ORIGIN: &str = "https://console.example.com:8443";
const DAY: f64 = 86400.0;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        other => panic!("not an object: {other}"),
    }
}

/// A session's board address: its agent id, whose bearer it calls with and
/// the headers it sends.
struct Session {
    id: String,
    principal: &'static str,
    headers: HashMap<String, String>,
}

/// The bearer of `principal`.
fn bearer(principal: &str) -> String {
    if principal == CALLER {
        TOKEN.to_string()
    } else {
        format!("{principal}-token")
    }
}

/// A receipt's or an offer's decision and reason.
fn wake(v: &Value) -> (&str, &str) {
    (
        v["decision"].as_str().unwrap_or_default(),
        v["reason"].as_str().unwrap_or_default(),
    )
}

/// A software Ed25519 passkey, never used outside tests. It keeps a
/// signature counter, as most hardware keys do.
struct Passkey {
    pair: Ed25519KeyPair,
    credential: Vec<u8>,
    count: u32,
}

impl Passkey {
    fn new(name: &str) -> Self {
        let seed = Sha256::digest(format!("board-recovery-fixture:{name}").as_bytes());
        Self {
            pair: Ed25519KeyPair::from_seed_unchecked(&seed).unwrap(),
            credential: seed[..16].to_vec(),
            count: 1,
        }
    }

    fn id(&self) -> String {
        b64(&self.credential)
    }

    /// The COSE OKP key `{1: 1, 3: -8, -1: 6, -2: x}`.
    fn cose_key(&self) -> Vec<u8> {
        let mut out = vec![0xa4, 0x01, 0x01, 0x03, 0x27, 0x20, 0x06, 0x21, 0x58, 0x20];
        out.extend_from_slice(self.pair.public_key().as_ref());
        out
    }

    fn client_data(kind: &str, payload: &str) -> String {
        json!({"type": kind, "challenge": b64(&Sha256::digest(payload.as_bytes())),
               "origin": ORIGIN, "crossOrigin": false})
        .to_string()
    }

    fn authenticator_data(&self, flags: u8) -> Vec<u8> {
        let mut out = Sha256::digest(RP_ID.as_bytes()).to_vec();
        out.push(flags);
        out.extend_from_slice(&self.count.to_be_bytes());
        out
    }

    /// The signed completion of `issued`, with one fresh tap: its counter is
    /// one past the last.
    fn sign(&mut self, issued: &Value) -> Value {
        self.count += 1;
        let client = Self::client_data("webauthn.get", issued["payload"].as_str().unwrap());
        // User present and verified.
        let data = self.authenticator_data(0x05);
        let mut signed = data.clone();
        signed.extend_from_slice(&Sha256::digest(client.as_bytes()));
        let signature = self.pair.sign(&signed);
        json!({"payload": issued["payload"], "mac": issued["mac"],
               "assertion": {"id": self.id(), "rawId": self.id(), "type": "public-key",
                   "response": {"clientDataJSON": b64(client.as_bytes()),
                       "authenticatorData": b64(&data),
                       "signature": b64(signature.as_ref())}}})
    }

    /// The registration of this key against `issued`, attestation `none`.
    fn register(&self, issued: &Value) -> Value {
        let client = Self::client_data("webauthn.create", issued["payload"].as_str().unwrap());
        // User present and verified, attested credential data included.
        let mut data = self.authenticator_data(0x45);
        data.extend_from_slice(&[0; 16]);
        data.extend_from_slice(&(self.credential.len() as u16).to_be_bytes());
        data.extend_from_slice(&self.credential);
        data.extend_from_slice(&self.cose_key());
        // CBOR `{"fmt": "none", "attStmt": {}, "authData": <data>}`.
        let mut attestation = b"\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x58".to_vec();
        attestation.push(u8::try_from(data.len()).unwrap());
        attestation.extend_from_slice(&data);
        json!({"payload": issued["payload"], "mac": issued["mac"],
               "attestation": {"id": self.id(), "rawId": self.id(), "type": "public-key",
                   "response": {"clientDataJSON": b64(client.as_bytes()),
                       "attestationObject": b64(&attestation)}}})
    }
}

struct Fixture {
    app: Arc<App>,
}

impl Fixture {
    async fn new(configure: impl FnOnce(&mut CoordinationConfig)) -> Self {
        let dsn = super::fixture_dsn::board_dsn();
        let path = PathBuf::from(std::env::var("PL_W2F_BOARD_CONFIG").expect("fixture config"));
        let mut config = crate::config::load(&path).unwrap();
        config.coordination.allowed_principals = vec![CALLER.into()];
        config.coordination.maintainer_rp_id = RP_ID.into();
        config.coordination.maintainer_origin = ORIGIN.into();
        configure(&mut config.coordination);
        // The other principals a test admits get a bearer of their own.
        let mut others = config.coordination.allowed_principals.clone();
        others.retain(|principal| principal != CALLER);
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
        let tokens = EnvTokens {
            map: others.into_iter().map(|p| (bearer(&p), p)).collect(),
            single: Some(TOKEN.into()),
        };
        let f = Self {
            app: Arc::new(App::new(service, tokens, principals, None, board)),
        };
        for table in [
            "coordination_wakes",
            "coordination_lease_waiters",
            "coordination_leases",
            "maintainer_passkeys",
            "maintainer_bootstrap",
            "maintainer_nonces",
        ] {
            f.sql(&format!("DELETE FROM {table}"), &[]).await;
        }
        f
    }

    async fn sql(&self, statement: &str, args: &[&(dyn ToSql + Sync)]) -> u64 {
        let storage = self.app.service.snapshot().storage.unwrap();
        storage.client().execute(statement, args).await.unwrap()
    }

    async fn count(&self, query: &str, args: &[&(dyn ToSql + Sync)]) -> i64 {
        let storage = self.app.service.snapshot().storage.unwrap();
        storage
            .client()
            .query_one(query, args)
            .await
            .unwrap()
            .get(0)
    }

    // ── a session's own calls ──────────────────────────────────────────────

    async fn session(&self, label: &str, project: &str, capabilities: Value) -> Session {
        self.session_of(CALLER, label, project, capabilities).await
    }

    async fn session_of(
        &self,
        principal: &'static str,
        label: &str,
        project: &str,
        capabilities: Value,
    ) -> Session {
        let row = self
            .app
            .board
            .dispatch(
                "register",
                object(json!({"label": label, "project": project, "capabilities": capabilities})),
                &HashMap::new(),
                principal,
            )
            .await
            .unwrap_or_else(|e| panic!("register {label}: {e:?}"));
        let id = row["agent_id"].as_str().unwrap().to_string();
        let headers = HashMap::from([
            ("x-pl-agent".to_string(), id.clone()),
            (
                "x-pl-agent-key".to_string(),
                row["credential"].as_str().unwrap().to_string(),
            ),
        ]);
        Session {
            id,
            principal,
            headers,
        }
    }

    async fn call(&self, s: &Session, action: &str, params: Value) -> Value {
        self.app
            .board
            .dispatch(action, object(params), &s.headers, s.principal)
            .await
            .unwrap_or_else(|e| panic!("{action}: {e:?}"))
    }

    /// Arm a wake listener for `s`; its attachment generation.
    async fn listen(&self, s: &Session) -> i64 {
        let attached = self
            .call(
                s,
                "attach",
                json!({"attachment_id": "listener", "ring": true, "ring_armed_until": now() + 60.0}),
            )
            .await;
        attached["generation"].as_i64().unwrap()
    }

    /// The ring the listener's next heartbeat is handed.
    async fn offer(&self, s: &Session, generation: i64) -> Value {
        self.call(
            s,
            "heartbeat",
            json!({"attachment_id": "listener", "generation": generation,
                   "ring_armed_until": now() + 60.0}),
        )
        .await["wake"]
            .clone()
    }

    /// One message between sessions: its wake receipt.
    async fn mail(&self, from: &Session, to: &Session, urgent: bool) -> Value {
        self.call(
            from,
            "send",
            json!({"to": to.id, "text": "a peer's message", "urgent": urgent,
                   "request_id": uuid::Uuid::new_v4().simple().to_string()}),
        )
        .await["wake"]
            .clone()
    }

    async fn pending(&self, s: &Session) -> Vec<Value> {
        self.call(s, "receive", json!({})).await["messages"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Let `seconds` pass for the sessions' last calls and attachments, mail,
    /// leases, queues and rings. The audit log is hashed and stays as written,
    /// so never age a waiter queued for its second turn: the daemon knows it
    /// by the time of its log entry.
    async fn age(&self, seconds: f64) {
        for (table, columns) in [
            (
                "coordination_agents",
                &["created_at", "last_activity", "lease_until"][..],
            ),
            (
                "coordination_messages",
                &["created_at", "expires_at", "first_read_at"],
            ),
            (
                "coordination_leases",
                &["acquired_at", "expires_at", "expected_end", "freed_at"],
            ),
            ("coordination_lease_waiters", &["enqueued_at"]),
            (
                "coordination_wakes",
                &["ring_at", "created_at", "served_at"],
            ),
        ] {
            let moved: Vec<String> = columns.iter().map(|c| format!("{c}={c}-$1")).collect();
            self.sql(
                &format!("UPDATE {table} SET {}", moved.join(",")),
                &[&seconds],
            )
            .await;
        }
    }

    /// Copy the retained message `id` `n` times, made at `created_at`, each
    /// with a request id and a place in the mailbox of its own.
    async fn copy_message(&self, id: &str, n: i32, created_at: f64) {
        let made = self
            .sql(
                "INSERT INTO coordination_messages (message_id,sender_agent_id,recipient_agent_id,\
                 sender_principal,project,task,text,request_id,fingerprint,recipient_sequence,hlc,\
                 created_at,expires_at,wake,origin,maintainer_proof) \
                 SELECT md5(m.message_id||'-'||n),m.sender_agent_id,m.recipient_agent_id,\
                 m.sender_principal,m.project,m.task,m.text,'copy-'||n,m.fingerprint,\
                 a.next_sequence+n,m.hlc,$2,m.expires_at,m.wake,m.origin,m.maintainer_proof \
                 FROM coordination_messages m JOIN coordination_agents a \
                 ON a.agent_id=m.recipient_agent_id, generate_series(1,$3) n WHERE m.message_id=$1",
                &[&id, &created_at, &n],
            )
            .await;
        assert_eq!(made, n as u64, "copies of {id}");
        self.sql(
            "UPDATE coordination_agents SET next_sequence=next_sequence+$2 WHERE agent_id=\
             (SELECT recipient_agent_id FROM coordination_messages WHERE message_id=$1)",
            &[&id, &i64::from(n)],
        )
        .await;
    }

    /// One HTTP request with `principal`'s bearer and `headers`: the status
    /// and the answer.
    async fn request(
        &self,
        method: &str,
        path: &str,
        principal: &str,
        headers: &HashMap<String, String>,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {}", bearer(principal)))
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let request = request
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .unwrap();
        // A task of its own, as the server runs each request: the maintainer
        // routes' debug-build futures would overflow a test thread's stack.
        let app = axum::extract::State(self.app.clone());
        let response = tokio::spawn(crate::http::handle(app, request))
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    // ── the maintainer's calls ─────────────────────────────────────────────

    async fn http(&self, method: &str, route: &str, body: Option<&Value>) -> (u16, Value) {
        let path = format!("/api/maintainer{route}");
        self.request(method, &path, CALLER, &HashMap::new(), body)
            .await
    }

    async fn accepted(&self, route: &str, body: &Value) -> Value {
        let (status, answer) = self.http("POST", route, Some(body)).await;
        assert_eq!(status, 200, "{route}: {answer}");
        answer
    }

    /// `body` is refused as `status` `code`, and no row in [`Self::rows`]
    /// changes.
    async fn refused(&self, route: &str, body: &Value, status: u16, code: &str) {
        let before = self.rows().await;
        let answer = self.http("POST", route, Some(body)).await;
        assert_eq!(answer, (status, json!({"error": code})), "{route}");
        assert_eq!(self.rows().await, before, "{route}: a refusal changed rows");
    }

    /// The count and a digest of the rows of every board table, the
    /// maintainer's keys, codes and spent challenges, and the Console
    /// sign-ins a cancelled key ends.
    async fn rows(&self) -> Vec<(&'static str, i64, String)> {
        let storage = self.app.service.snapshot().storage.unwrap();
        let mut out = Vec::new();
        for table in [
            "coordination_agents",
            "coordination_messages",
            "coordination_events",
            "coordination_leases",
            "coordination_lease_waiters",
            "coordination_wakes",
            "maintainer_passkeys",
            "maintainer_bootstrap",
            "maintainer_nonces",
            "console_sessions",
        ] {
            let row = storage
                .client()
                .query_one(
                    &format!(
                        "SELECT count(*),md5(coalesce(string_agg(r,chr(10) ORDER BY r),'')) \
                         FROM (SELECT row_to_json(t)::text AS r FROM {table} t) all_rows"
                    ),
                    &[],
                )
                .await
                .unwrap();
            out.push((table, row.get(0), row.get(1)));
        }
        out
    }

    /// The daemon's challenge for `purpose`, which a passkey then signs.
    async fn challenge(&self, purpose: &str, fields: Value) -> Value {
        let mut body = object(fields);
        body.insert("purpose".into(), json!(purpose));
        self.accepted("/challenge", &Value::Object(body)).await
    }

    /// Enrol `key` as the host leaves it once confirmed: active, made
    /// `age` seconds ago and past its quarantine.
    async fn enrol(&self, key: &Passkey, age: f64) {
        let at = now() - age;
        self.sql(
            "INSERT INTO maintainer_passkeys (credential_id,public_key,alg,sign_count,label,\
             enrolled_by,state,active_from,created_at) \
             VALUES ($1,$2,-8,$3,'fixture key','bootstrap','active',$4,$4)",
            &[&key.id(), &key.cose_key(), &i64::from(key.count), &at],
        )
        .await;
    }

    /// The bank's one signing key.
    async fn maintainer(&self) -> Passkey {
        let key = Passkey::new("primary");
        self.enrol(&key, 10.0 * DAY).await;
        key
    }

    async fn set_key(&self, key: &Passkey, assignments: &str) {
        let changed = self
            .sql(
                &format!("UPDATE maintainer_passkeys SET {assignments} WHERE credential_id=$1"),
                &[&key.id()],
            )
            .await;
        assert_eq!(changed, 1, "{assignments}");
    }

    /// A message the maintainer signs to `to`: the route's answer.
    async fn maintainer_mail(&self, key: &mut Passkey, to: &Session, text: &str) -> Value {
        let issued = self
            .challenge("send", json!({"to": to.id, "text": text, "urgent": false}))
            .await;
        self.accepted("/send", &key.sign(&issued)).await
    }

    /// Make `to` its project's conductor, as the maintainer does in the
    /// Console.
    async fn make_conductor(&self, key: &mut Passkey, project: &str, to: &Session) {
        let issued = self
            .challenge(
                "grant-conductor",
                json!({"project": project, "agent_id": to.id, "hold": 3600}),
            )
            .await;
        self.accepted("/role", &key.sign(&issued)).await;
    }
}
