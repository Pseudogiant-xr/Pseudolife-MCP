//! The actions the maintainer signs with a passkey: what must never happen
//! is one taken without a valid signature, or a signature that counts twice
//! or for something else.
//!
//! `assertion_invalid` is the answer to every bad signature, so a refusal
//! alone could come from a broken fixture. Where a refusal rests on a state
//! that can be put right, the very same body therefore succeeds afterwards,
//! which also shows that the refusal spent neither the challenge nor the key's
//! counter. The others (an altered payload, a spent challenge, a wrong or
//! burned code, a revoked key's registration) stand beside a request that
//! succeeds and differs from them in that one thing.

use super::*;

const PROJECT: &str = "recovery-signed";
const WITHDRAWN: &str = "the maintainer withdrew this message; do not act on it";

fn message_id(sent: &Value) -> String {
    sent["message_id"].as_str().unwrap().to_string()
}

/// `maintainer-mail`: one signature sends one message, whatever is sent
/// again and wherever. The maintainer can withdraw it before it is read and
/// after, when a follow-up says so, and the sent log shows all of it.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_signed_message_is_sent_once_and_can_be_withdrawn() {
    let f = Fixture::new(|_| {}).await;
    let mut key = f.maintainer().await;
    let s = f.session("recipient", PROJECT, json!({})).await;
    let other = f.session("other", PROJECT, json!({})).await;
    // The maintainer's own board address is made by the first signed send.
    f.maintainer_mail(&mut key, &other, "hello").await;

    let issued = f
        .challenge(
            "send",
            json!({"to": s.id, "text": "Inspect the fixture.", "urgent": false}),
        )
        .await;
    let body = key.sign(&issued);
    for route in ["/role", "/repudiate", "/cancel", "/revoke", "/enrol"] {
        f.refused(route, &body, 403, "assertion_invalid").await;
    }
    let mut edited = body.clone();
    edited["payload"] = json!(
        body["payload"]
            .as_str()
            .unwrap()
            .replace("Inspect", "Delete")
    );
    f.refused("/send", &edited, 403, "assertion_invalid").await;
    // Nor a payload the daemon never issued, with a good signature over it.
    let forged = json!({"payload": edited["payload"], "mac": issued["mac"]});
    f.refused("/send", &key.sign(&forged), 403, "assertion_invalid")
        .await;
    let first = message_id(&f.accepted("/send", &body).await);
    // The browser's retry, then a second tap on the spent challenge.
    f.refused("/send", &body, 410, "challenge_spent").await;
    f.refused("/send", &key.sign(&issued), 410, "challenge_spent")
        .await;

    // Withdrawn before it was read: nothing of it reaches the session.
    let issued = f.challenge("repudiate", json!({"message_id": first})).await;
    let withdrawn = f.accepted("/repudiate", &key.sign(&issued)).await;
    assert_eq!(withdrawn["follow_up"], Value::Null, "{withdrawn}");
    let read = f.call(&s, "receive", json!({"ack": true})).await;
    let read = read["messages"].as_array().unwrap();
    assert_eq!(read.len(), 1, "one signature, one message: {read:?}");
    assert_eq!(read[0]["message_id"], json!(first));
    assert_eq!(read[0]["text"], WITHDRAWN);
    assert_eq!(read[0].get("verified"), None, "{read:?}");

    // Withdrawn after the session acknowledged it: it is told.
    let sent = f.maintainer_mail(&mut key, &s, "A second one.").await;
    let second = message_id(&sent);
    let read = f.call(&s, "receive", json!({"ack": true})).await;
    let read = read["messages"].as_array().unwrap();
    assert_eq!(read.len(), 1, "{read:?}");
    assert_eq!(read[0]["text"], "A second one.");
    assert_eq!(read[0]["verified"]["by"], "passkey", "{read:?}");
    let issued = f
        .challenge("repudiate", json!({"message_id": second}))
        .await;
    let withdrawn = f.accepted("/repudiate", &key.sign(&issued)).await;
    let told = f.pending(&s).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["message_id"], withdrawn["follow_up"]);
    assert_eq!(told[0]["origin"], "maintainer");
    let text = told[0]["text"].as_str().unwrap();
    assert!(
        text.contains(&second) && text.contains("do not act on it"),
        "{text}"
    );

    let (status, log) = f.http("GET", "/sent", None).await;
    assert_eq!(status, 200, "{log}");
    let log: Vec<(Value, bool, bool)> = log["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["recipient_agent_id"] == json!(s.id))
        .map(|m| {
            (
                m["message_id"].clone(),
                m["acknowledged_at"].is_number(),
                m["repudiated_at"].is_number(),
            )
        })
        .collect();
    assert_eq!(
        log,
        [
            (withdrawn["follow_up"].clone(), false, false),
            (json!(second), true, true),
            (json!(first), true, true),
        ],
        "newest first"
    );
}

/// Issue a one-time enrolment code as `pseudolife-mcp maintainer enrol-code`
/// leaves it: the only unused one.
async fn host_code(f: &Fixture, code: &str) {
    f.sql(
        "DELETE FROM maintainer_bootstrap WHERE used_at IS NULL",
        &[],
    )
    .await;
    f.sql(
        "INSERT INTO maintainer_bootstrap (code_hash,expires_at) VALUES ($1,$2)",
        &[
            &hex::encode(Sha256::digest(code.as_bytes())),
            &(now() + 600.0),
        ],
    )
    .await;
}

/// `maintainer-bootstrap-refusals`: the host's one-time code enrols the
/// first passkey only while it is unexpired and guessed wrong fewer than
/// five times, no other key is live, and the key itself was not revoked
/// before.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn the_first_passkey_needs_a_good_code_and_a_bank_without_one() {
    let f = Fixture::new(|_| {}).await;
    let key = Passkey::new("primary");
    let issued = f
        .challenge("enrol-bootstrap", json!({"label": "first"}))
        .await;
    let with = |key: &Passkey, code: &str| {
        let mut body = key.register(&issued);
        body["code"] = json!(code);
        body
    };
    let wrong_guess = || async {
        let (status, answer) = f
            .http("POST", "/enrol", Some(&with(&key, "0000000000")))
            .await;
        assert_eq!(
            (status, answer),
            (403, json!({"error": "bootstrap_code_invalid"}))
        );
    };

    host_code(&f, "BOARDTESTA").await;
    for _ in 0..5 {
        wrong_guess().await;
    }
    let burned = with(&key, "BOARDTESTA");
    f.refused("/enrol", &burned, 403, "bootstrap_code_invalid")
        .await;

    // A new code, with one guess fewer against it.
    host_code(&f, "BOARDTESTB").await;
    for _ in 0..4 {
        wrong_guess().await;
    }
    let good = with(&key, "BOARDTESTB");
    let expire = "UPDATE maintainer_bootstrap SET expires_at=$1";
    f.sql(expire, &[&(now() - 1.0)]).await;
    f.refused("/enrol", &good, 403, "bootstrap_code_invalid")
        .await;
    f.sql(expire, &[&(now() + 600.0)]).await;

    // Another key went live after the challenge was issued.
    let other = Passkey::new("other");
    f.enrol(&other, DAY).await;
    f.refused("/enrol", &good, 409, "enrolment_closed").await;
    f.set_key(&other, "state='revoked'").await;
    let revoked = with(&other, "BOARDTESTB");
    f.refused("/enrol", &revoked, 403, "assertion_invalid")
        .await;

    let enrolled = f.accepted("/enrol", &good).await;
    assert_eq!(enrolled["credential_id"], json!(key.id()));
    // The host still has to confirm it.
    assert_eq!(enrolled["state"], "pending", "{enrolled}");
}

/// `maintainer-key-refusals`, cancelling: a new passkey can be cancelled
/// only during its 24-hour wait, only by an older one, and only once. The
/// cancelled key's Console sign-ins end with it, and with no refusal.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn only_a_newer_waiting_passkey_can_be_cancelled() {
    let f = Fixture::new(|_| {}).await;
    let mut primary = f.maintainer().await;
    let mut spare = Passkey::new("spare");
    let approval = f
        .challenge("enrol-approve", json!({"label": "spare"}))
        .await;
    let approved = f.accepted("/enrol", &primary.sign(&approval)).await;
    f.accepted("/enrol", &spare.register(&approved)).await;
    f.sql(
        "INSERT INTO console_sessions (session_id,token_hash,principal,source,issuer,method,\
         created_at,expires_at) VALUES ('spare','spare','default','environment',$1,'passkey',$2,$3)",
        &[&spare.id(), &now(), &(now() + DAY)],
    )
    .await;
    let ended = "SELECT count(*) FROM console_sessions WHERE issuer=$1 AND revoked_at IS NOT NULL";
    let cancel = |key: &Passkey| f.challenge("cancel", json!({"credential_id": key.id()}));

    let body = primary.sign(&cancel(&spare).await);
    let wait = format!("active_from={}", now() + DAY);
    f.set_key(&spare, "active_from=created_at").await;
    f.refused("/cancel", &body, 403, "assertion_invalid").await;
    f.set_key(&spare, &format!("{wait},state='revoked'")).await;
    f.refused("/cancel", &body, 403, "assertion_invalid").await;

    // The newer key, its wait over, against the older one in a wait.
    f.set_key(&spare, "active_from=created_at,state='active'")
        .await;
    f.set_key(&primary, &wait).await;
    let reversed = spare.sign(&cancel(&primary).await);
    f.refused("/cancel", &reversed, 403, "assertion_invalid")
        .await;
    f.set_key(&primary, "active_from=created_at").await;

    f.set_key(&spare, &wait).await;
    let cancelled = f.accepted("/cancel", &body).await;
    assert_eq!(cancelled["state"], "revoked", "{cancelled}");
    assert_eq!(f.count(ended, &[&spare.id()]).await, 1);

    // The reversed signature was good: with the ages swapped it counts.
    f.set_key(
        &spare,
        "active_from=created_at-1e6,created_at=created_at-1e6,state='active'",
    )
    .await;
    f.set_key(&primary, &wait).await;
    f.accepted("/cancel", &reversed).await;
}

/// `maintainer-key-refusals`, enrolling: an approval is worth nothing once
/// the key that signed it is revoked.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn an_approval_dies_with_the_passkey_that_gave_it() {
    let f = Fixture::new(|_| {}).await;
    let mut primary = f.maintainer().await;
    let third = Passkey::new("third");
    let approval = f
        .challenge("enrol-approve", json!({"label": "third"}))
        .await;
    let approved = f.accepted("/enrol", &primary.sign(&approval)).await;
    let registration = third.register(&approved);

    f.set_key(&primary, "state='revoked'").await;
    f.refused("/enrol", &registration, 403, "assertion_invalid")
        .await;
    f.set_key(&primary, "state='active'").await;
    let added = f.accepted("/enrol", &registration).await;
    assert_eq!(added["state"], "active", "{added}");
    // And one approval adds one key.
    let fourth = Passkey::new("fourth").register(&approved);
    f.refused("/enrol", &fourth, 410, "challenge_spent").await;
}

/// `maintainer-recipient-refusals`: a signed role grant and a signed message
/// are for the session the maintainer saw. If it is gone, no longer a
/// session of its own, revoked or moved to another project, or a role
/// changed hands, before the signature arrives, nothing happens.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_signature_is_for_the_recipient_and_the_roles_it_was_shown() {
    let f = Fixture::new(|_| {}).await;
    let mut key = f.maintainer().await;
    let s = f.session("recipient", PROJECT, json!({})).await;
    let other = f.session("other", PROJECT, json!({})).await;
    f.maintainer_mail(&mut key, &other, "hello").await;
    let fields = json!({"project": PROJECT, "agent_id": s.id, "hold": 3600});
    let role = key.sign(&f.challenge("grant-conductor", fields).await);
    let fields = json!({"to": s.id, "text": "Take the role.", "urgent": false});
    let send = key.sign(&f.challenge("send", fields).await);

    let away = "f".repeat(32);
    let credential = Sha256::digest(s.headers["x-pl-agent-key"].as_bytes());
    let credential = format!("credential_hash='{}'", hex::encode(credential));
    // $2 is used by one change only; the cast gives it a type in each.
    let update = |assignment: &str| {
        format!(
            "UPDATE coordination_agents SET {assignment} WHERE agent_id=$1 OR agent_id=$2::text"
        )
    };
    let child = "parent_thread='00000000-0000-4000-8000-000000000001'";
    for (change, back, status, code) in [
        ("agent_id=$2", "agent_id=$1", 404, "recipient_unknown"),
        (
            "principal='daemon'",
            "principal='default'",
            400,
            "recipient_reserved",
        ),
        (child, "parent_thread=NULL", 400, "recipient_reserved"),
        (
            "credential_hash=NULL",
            credential.as_str(),
            404,
            "recipient_unknown",
        ),
    ] {
        assert_eq!(f.sql(&update(change), &[&s.id, &away]).await, 1);
        f.refused("/role", &role, status, code).await;
        f.refused("/send", &send, status, code).await;
        assert_eq!(f.sql(&update(back), &[&s.id, &away]).await, 1);
    }

    let project = "UPDATE coordination_agents SET project=$1 WHERE agent_id=$2";
    f.sql(project, &[&"elsewhere", &s.id]).await;
    f.refused("/role", &role, 400, "invalid_request").await;
    f.sql(project, &[&PROJECT, &s.id]).await;

    // Another session became the conductor, then the coordinator.
    for lease in ["conductor", "coordinator"] {
        let name = format!("{lease}:{PROJECT}");
        f.sql(
            "INSERT INTO coordination_leases (name,holder_agent_id,holder_principal,fence,\
             acquired_at,expires_at) VALUES ($1,$2,'default',\
             nextval('coordination_lease_fence'),$3,$4)",
            &[&name, &other.id, &now(), &(now() + DAY)],
        )
        .await;
        f.refused("/role", &role, 409, "role_changed").await;
        f.sql("DELETE FROM coordination_leases WHERE name=$1", &[&name])
            .await;
    }

    let granted = f.accepted("/role", &role).await;
    assert_eq!(granted["agent_id"], json!(s.id), "{granted}");
    f.accepted("/send", &send).await;
    let read = f.pending(&s).await;
    assert_eq!(read.len(), 1, "{read:?}");
    assert_eq!(read[0]["text"], "Take the role.");
}

/// `maintainer-mail-refusals`: a signed message is held to the board's 60 a
/// minute and 256 waiting; a withdrawal needs the message still there and
/// the key still good.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn signed_mail_and_its_withdrawal_keep_to_the_boards_limits() {
    let f = Fixture::new(|_| {}).await;
    let mut key = f.maintainer().await;
    let s = f.session("recipient", PROJECT, json!({})).await;
    let first = message_id(&f.maintainer_mail(&mut key, &s, "first").await);
    let copies = "DELETE FROM coordination_messages WHERE recipient_agent_id=$1 \
                  AND request_id LIKE 'copy-%'";
    let one_copy = format!("{copies} AND request_id='copy-1'");
    let send = |text: &str| f.challenge("send", json!({"to": s.id, "text": text, "urgent": false}));

    // Sixty sends by the maintainer within the minute, the first included.
    // Theirs is a time to come, so a slow run cannot let the minute pass.
    let body = key.sign(&send("over the rate").await);
    f.sql(
        "UPDATE coordination_messages SET created_at=$2 WHERE message_id=$1",
        &[&first, &(now() + 3600.0)],
    )
    .await;
    f.copy_message(&first, 59, now() + 3600.0).await;
    f.refused("/send", &body, 429, "rate_capped").await;
    f.sql(&one_copy, &[&s.id]).await;
    f.accepted("/send", &body).await;
    f.sql(copies, &[&s.id]).await;

    // Two messages wait already; 254 old ones fill the mailbox.
    let body = key.sign(&send("into a full mailbox").await);
    f.copy_message(&first, 254, 1.0).await;
    f.refused("/send", &body, 429, "rate_capped").await;
    f.sql(&one_copy, &[&s.id]).await;
    f.accepted("/send", &body).await;
    f.sql(copies, &[&s.id]).await;

    let issued = f.challenge("repudiate", json!({"message_id": first})).await;
    let body = key.sign(&issued);
    let rename = "UPDATE coordination_messages SET message_id=$2 WHERE message_id=$1";
    f.sql(rename, &[&first, &"gone"]).await;
    f.refused("/repudiate", &body, 404, "message_not_found")
        .await;
    f.sql(rename, &[&"gone", &first]).await;
    f.set_key(&key, "state='revoked'").await;
    f.refused("/repudiate", &body, 403, "assertion_invalid")
        .await;
    f.set_key(&key, "state='active'").await;
    let withdrawn = f.accepted("/repudiate", &body).await;
    assert_eq!(withdrawn["message_id"], json!(first));
    assert_eq!(f.pending(&s).await[0]["text"], WITHDRAWN);
}
