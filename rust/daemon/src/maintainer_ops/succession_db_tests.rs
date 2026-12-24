//! #2478 and the maintainer's withdrawal: a maintainer instruction that a
//! session acknowledged can still be withdrawn after its T3 Code thread was
//! taken over by a later session, and the follow-up reaches the address that
//! read it (where it stays and is flagged to the later session). Run through
//! `python -m board.boundary --succession-maintainer`. The passkey ceremony
//! is out of this fixture's reach, so the signed send and the withdrawal are
//! called below the signature check, with a synthetic proof object; every
//! takeover comes from a real attach. Ids are synthetic placeholders.

use crate::board::Board;
use crate::board::mail::SendArgs;
use crate::board::store::MAINTAINER_PRINCIPAL;
use crate::config::DaemonEnv;
use crate::service::Service;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const PRINCIPAL: &str = "alice";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000201";

type Headers = HashMap<String, String>;

fn params(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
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

    async fn session(&self, label: &str) -> (String, Headers) {
        let r = self
            .call(
                "register",
                json!({"label": label,
                       "capabilities": {"pull": true, "channel": false, "resumable": true, "ring": true}}),
                &HashMap::new(),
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

    async fn attach(&self, h: &Headers, attachment: char) -> Value {
        self.call(
            "attach",
            json!({"attachment_id": attachment.to_string().repeat(32),
                   "host": {"kind": "t3", "thread_id": THREAD, "env": ENV}}),
            h,
        )
        .await
    }
}

#[tokio::test]
#[ignore = "requires a disposable board database through board.boundary --succession-maintainer"]
async fn a_withdrawal_after_a_takeover_reaches_the_session_that_read_the_instruction() {
    let f = Fixture::new().await;
    let (a, ah) = f.session("earlier session").await;
    let attached = f.attach(&ah, 'a').await;
    assert_eq!(attached["host"], json!({"kind": "t3", "generation": 1}));

    let mut conn = f.board.conn.lock().await;
    let client = conn.client().await.unwrap();
    let maintainer = f
        .board
        .store
        .register(client, MAINTAINER_PRINCIPAL, &Map::new())
        .await
        .unwrap();
    let identity = (
        maintainer["agent_id"].as_str().unwrap().to_string(),
        maintainer["credential"].as_str().unwrap().to_string(),
    );
    let proof = json!({"label": "fixture key"});
    let sent = f
        .board
        .store
        .send(
            client,
            MAINTAINER_PRINCIPAL,
            &identity.0,
            &identity.1,
            SendArgs {
                to: Some(&json!(a)),
                text: &json!("an instruction"),
                request_id: &json!("instruction"),
                reply_to: None,
                clears: None,
                urgent: None,
                hlc: String::new(),
                expected_writer_epoch: None,
                enforce_writer_epoch: false,
                notice: false,
                lease_grant: false,
                maintainer_proof: Some(proof.clone()),
                claim: false,
                probe_busy: false,
                grant_fence: None,
                exact: false,
            },
        )
        .await
        .unwrap();
    let instruction = sent["message_id"].as_str().unwrap().to_string();
    drop(conn);

    // A reads and acknowledges it, then its thread is taken over by B.
    f.call("ack", json!({"message_id": instruction}), &ah).await;
    f.call(
        "detach",
        json!({"attachment_id": "a".repeat(32), "generation": attached["generation"]}),
        &ah,
    )
    .await;
    let (_b, bh) = f.session("later session").await;
    let taken = f.attach(&bh, 'b').await;
    assert_eq!(taken["host"], json!({"kind": "t3", "generation": 1}));

    // The maintainer withdraws it: the withdrawal holds and its follow-up
    // goes to A, the address that read the instruction.
    let ready = f.board.full_tier().await.unwrap();
    let stamp = crate::board::dispatch::stamp(&ready);
    let mut conn = f.board.conn.lock().await;
    let client = conn.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let fields = params(json!({"message_id": instruction, "nonce": "withdrawal"}));
    let withdrawn = super::mail::repudiate(
        &f.board.store,
        &tx,
        &fields,
        &proof,
        &identity,
        stamp,
        MAINTAINER_PRINCIPAL,
    )
    .await;
    let withdrawn = match withdrawn {
        Ok(v) => v,
        Err(super::Refusal::Board(e)) => panic!("withdrawal refused: {:?}", e.public()),
        Err(super::Refusal::Detail(code, d)) => panic!("withdrawal refused: {code} {d}"),
        Err(super::Refusal::Code(code, check)) => panic!("withdrawal refused: {code} ({check})"),
    };
    tx.commit().await.unwrap();
    drop(conn);
    let follow = withdrawn["follow_up"]
        .as_str()
        .expect("a follow-up was sent");
    let storage = f.service.snapshot().storage.unwrap();
    let row = storage
        .client()
        .query_one(
            "SELECT (SELECT repudiated_at FROM coordination_messages WHERE message_id=$1),\
             (SELECT recipient_agent_id FROM coordination_messages WHERE message_id=$2)",
            &[&instruction, &follow],
        )
        .await
        .unwrap();
    assert!(
        row.get::<_, Option<f64>>(0).is_some(),
        "the withdrawal holds"
    );
    assert_eq!(row.get::<_, String>(1), a, "the follow-up reaches A");

    // The follow-up is the maintainer's, so it stays on A, and B is told.
    let beat = f
        .call(
            "heartbeat",
            json!({"attachment_id": "b".repeat(32), "generation": taken["generation"]}),
            &bh,
        )
        .await;
    assert_eq!(
        beat["earlier_address_mail"][0]["agent_id"],
        json!(a),
        "{beat}"
    );
    assert_eq!(
        beat["earlier_address_mail"][0]["maintainer_pending"],
        json!(1)
    );
}
