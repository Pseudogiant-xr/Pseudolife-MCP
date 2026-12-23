//! What a passkey challenge is good for, on the test bank: the browser gets
//! the hash of the payload the daemon will check, and one browser signs in on
//! it, once, in time and at the Console's address. The challenge itself and the
//! swapped token were checked only by `console-passkey-signin` of `run.py`,
//! which CI does not run (part of #2547).
//!
//! A refused sign-in gets one answer whatever was wrong with it. Only who
//! signs with a good key for a machine that is gone is told so (409).

use super::*;
use crate::console_sessions::wall_now;

/// The daemon's MAC over `payload`, with the seeded secret.
fn mac(payload: &str) -> String {
    use hmac::Mac;
    let mut m = hmac::Hmac::<Sha256>::new_from_slice(&hex::decode(SECRET_HEX).unwrap()).unwrap();
    m.update(payload.as_bytes());
    hex::encode(m.finalize().into_bytes())
}

fn hash_of(payload: &Value) -> String {
    b64(&Sha256::digest(payload.as_str().unwrap().as_bytes()))
}

/// `issued` with one field of its payload changed and the challenge that goes
/// with the new payload, so a key signs it like any other. The MAC stays the
/// one the daemon made for the old payload.
fn altered(issued: &Value, field: &str, value: Value) -> Value {
    let mut fields: Value = serde_json::from_str(issued["payload"].as_str().unwrap()).unwrap();
    assert!(fields.get(field).is_some(), "{fields} has no {field}");
    fields[field] = value;
    let mut out = issued.clone();
    out["payload"] = json!(crate::pyjson::dumps_sorted_compact(&fields));
    out["publicKey"]["challenge"] = json!(hash_of(&out["payload"]));
    out
}

/// `issued` as the daemon would have issued it to end at `expires_at`.
fn ending_at(issued: &Value, expires_at: f64) -> Value {
    let mut out = altered(issued, "expires_at", json!(expires_at));
    out["mac"] = json!(mac(out["payload"].as_str().unwrap()));
    out
}

async fn forget(c: &tokio_postgres::Client, browsers: &[&str]) {
    let hashes: Vec<String> = browsers.iter().map(|b| sha(b)).collect();
    c.execute(
        "DELETE FROM console_sessions WHERE token_hash = ANY($1)",
        &[&hashes],
    )
    .await
    .unwrap();
}

async fn count(c: &tokio_postgres::Client, sql: &str, key: &str) -> i64 {
    c.query_one(sql, &[&key]).await.unwrap().get(0)
}

const SESSIONS_OF: &str = "SELECT count(*) FROM console_sessions WHERE token_hash = $1";

/// Whether the daemon lets the browser holding `token` read.
async fn signed_in(app: &Arc<App>, token: &str) -> bool {
    match call(app, bearer("GET", "/api/nope", token, None)).await.0 {
        404 => true,
        401 => false,
        other => panic!("neither admitted nor refused: {other}"),
    }
}

/// The three challenges a Console signs around signing in (sign in, bind the
/// key, revoke the key) carry the SHA-256 of their own payload, base64url
/// without padding: what the daemon compares the signature with. They name
/// the passkeys' host and offer the active keys, to sign in only those that
/// have a sign-in, and no two are the same.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_the_browser_gets_the_hash_of_the_payload_to_sign() {
    let _serial = DB_LOCK.lock().await;
    let (dsn, c, _t) = test_bank().await;
    let (unbound, bound) = (Soft::new("options-unbound", 1), Soft::new("options", 1));
    seed_key(&c, &unbound, None).await;
    seed_key(&c, &bound, Some("default")).await;
    // Seeding a key revokes every other.
    c.execute(
        "UPDATE maintainer_passkeys SET state = 'active' WHERE credential_id = $1",
        &[&unbound.id()],
    )
    .await
    .unwrap();
    let app = app(&dsn, true, vec![], true);
    let revoke = json!({"purpose": "revoke-self", "credential_id": bound.id()}).to_string();
    let ask = |purpose: &str| match purpose {
        "sign-in" => browser(
            CHALLENGE,
            Some(ORIGIN),
            "application/json",
            &challenge_body("challenge-options-browser"),
        ),
        "bind-sign-in" => bearer("POST", BIND, ENV_TOKEN, Some("{}")),
        _ => bearer(
            "POST",
            "/api/maintainer/challenge",
            ENV_TOKEN,
            Some(&revoke),
        ),
    };
    let key = |soft: &Soft| json!({"type": "public-key", "id": soft.id()});
    let all = json!([key(&unbound), key(&bound)]);
    for (purpose, keys) in [
        ("sign-in", json!([key(&bound)])),
        ("bind-sign-in", all.clone()),
        ("revoke-self", all),
    ] {
        let mut nonces = vec![];
        for _ in 0..2 {
            let asked = wall_now();
            let (status, _, issued) = call(&app, ask(purpose)).await;
            assert_eq!(status, 200, "{purpose}: {issued}");
            assert_eq!(
                issued["publicKey"],
                json!({"challenge": hash_of(&issued["payload"]), "rpId": RP_ID,
                    "userVerification": "required", "timeout": 120000,
                    "allowCredentials": keys}),
                "{purpose}"
            );
            let fields: Value = serde_json::from_str(issued["payload"].as_str().unwrap()).unwrap();
            assert_eq!(fields["purpose"], purpose);
            let left = fields["expires_at"].as_f64().unwrap() - asked;
            assert!((119.0..=180.0).contains(&left), "{purpose}: {left} s");
            nonces.push(fields["nonce"].clone());
        }
        assert_ne!(nonces[0], nonces[1], "{purpose}");
    }
}

/// A challenge signs in the browser it was issued to, once, within its two
/// minutes, at the Console's address, with a key that is still good. All else
/// gets the same refusal, signs nobody in and leaves the challenge good for
/// its own browser.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_a_challenge_is_for_one_browser_once_in_time_and_at_one_address() {
    let _serial = DB_LOCK.lock().await;
    let (dsn, c, _t) = test_bank().await;
    let mut soft = Soft::new("one-browser", 1);
    seed_key(&c, &soft, Some("default")).await;
    let (mine, other) = ("challenge-my-browser", "challenge-other-browser");
    let third = "challenge-third-browser";
    forget(&c, &[mine, other, third]).await;
    let app = app(&dsn, true, vec![], true);
    let (status, issued) = challenge(&app, mine).await;
    assert_eq!(status, 200, "{issued}");
    let (status, others) = challenge(&app, other).await;
    assert_eq!(status, 200, "{others}");

    let swapped = altered(&issued, "token_sha256", json!(sha(other)));
    let late = ending_at(&issued, wall_now() - 1.0);
    let mut elsewhere = issued.clone();
    elsewhere["publicKey"]["rpId"] = json!("evil.example.com");
    let mut mixed = signed(&others, &mut soft, ORIGIN);
    mixed["payload"] = issued["payload"].clone();
    mixed["mac"] = issued["mac"].clone();
    let evil = "https://evil.example.com";
    let cases = [
        (
            "another browser's token put in",
            ORIGIN,
            signed(&swapped, &mut soft, ORIGIN),
        ),
        ("another challenge's signature", ORIGIN, mixed),
        ("too late", ORIGIN, signed(&late, &mut soft, ORIGIN)),
        (
            "sent from another port",
            "https://console.example.com",
            signed(&issued, &mut soft, ORIGIN),
        ),
        (
            "sent from another host",
            evil,
            signed(&issued, &mut soft, ORIGIN),
        ),
        (
            "signed on another host's page",
            ORIGIN,
            signed(&issued, &mut soft, evil),
        ),
        (
            "signed for another host",
            ORIGIN,
            signed(&elsewhere, &mut soft, ORIGIN),
        ),
    ];
    let post = async |origin: &str, body: &Value| {
        let body = body.to_string();
        call_raw(
            &app,
            browser(SESSION, Some(origin), "application/json", &body),
        )
        .await
    };
    let refusal = post(ORIGIN, &json!({"payload": "", "mac": "", "assertion": {}})).await;
    assert_eq!(
        (refusal.0, refusal.2.as_slice()),
        (400, &br#"{"error": "signin_refused"}"#[..])
    );
    for (what, origin, body) in &cases {
        assert_eq!(post(origin, body).await, refusal, "{what}");
        for token in [mine, other] {
            assert_eq!(count(&c, SESSIONS_OF, &sha(token)).await, 0, "{what}");
            assert!(!signed_in(&app, token).await, "{what}");
        }
    }
    let flagged = "SELECT count(*) FROM maintainer_passkeys WHERE credential_id = $1 \
         AND flagged_at IS NOT NULL";
    assert_eq!(count(&c, flagged, &soft.id()).await, 0);

    // The late one was refused for its time alone: made the same way to end
    // half a minute from now, a challenge signs its browser in.
    let in_time = ending_at(&others, wall_now() + 30.0);
    let (status, _, out) = post(ORIGIN, &signed(&in_time, &mut soft, ORIGIN)).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&out));
    assert!(signed_in(&app, other).await);

    let body = signed(&issued, &mut soft, ORIGIN);
    let (status, _, out) = post(ORIGIN, &body).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&out));
    assert!(signed_in(&app, mine).await);
    // The same again. The browser's token would be refused as taken and the
    // key's counter as used, so both are put back: only the spent challenge
    // is left to refuse it.
    forget(&c, &[mine]).await;
    c.execute(
        "UPDATE maintainer_passkeys SET sign_count = 0 WHERE credential_id = $1",
        &[&soft.id()],
    )
    .await
    .unwrap();
    assert_eq!(post(ORIGIN, &body).await, refusal, "a second time");
    assert_eq!(count(&c, SESSIONS_OF, &sha(mine)).await, 0);

    // The key is revoked after its challenge was issued. Active again, the
    // same request signs in, so nothing else refused it.
    let (status, issued) = challenge(&app, third).await;
    assert_eq!(status, 200, "{issued}");
    let body = signed(&issued, &mut soft, ORIGIN);
    let set_state = "UPDATE maintainer_passkeys SET state = $2 WHERE credential_id = $1";
    c.execute(set_state, &[&soft.id(), &"revoked"])
        .await
        .unwrap();
    assert_eq!(post(ORIGIN, &body).await, refusal, "a revoked key");
    assert_eq!(count(&c, SESSIONS_OF, &sha(third)).await, 0);
    assert!(!signed_in(&app, third).await);
    c.execute(set_state, &[&soft.id(), &"active"])
        .await
        .unwrap();
    let (status, _, out) = post(ORIGIN, &body).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&out));
    forget(&c, &[other, third]).await;
}

/// A key that signs in as a paired machine stops with it: once the machine is
/// revoked, the browser it signed in is out and it signs no other in.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_a_passkey_signs_nobody_in_as_a_revoked_machine() {
    let _serial = DB_LOCK.lock().await;
    let (dsn, c, _t) = test_bank().await;
    let mut soft = Soft::new("machine", 1);
    seed_key(&c, &soft, Some("challenge-laptop")).await;
    let (before, after) = ("challenge-browser-before", "challenge-browser-after");
    forget(&c, &[before, after]).await;
    let forget_machine = "DELETE FROM principals WHERE principal = 'challenge-laptop'";
    c.batch_execute(forget_machine).await.unwrap();
    c.execute(
        "INSERT INTO principals (principal, token_hash, board, created_at, paired_at) \
         VALUES ('challenge-laptop', $1, TRUE, 0, 0)",
        &[&sha("challenge-laptop-token")],
    )
    .await
    .unwrap();
    let app = app(&dsn, true, vec![], true);
    // The daemon's look at the bank, every 10 s.
    let refresh = async || {
        let mut refresher =
            crate::principals::Refresher::new(dsn.clone(), app.store.clone(), vec![])
                .with_sessions(app.sessions.clone());
        assert!(refresher.refresh_once().await);
    };
    refresh().await;
    let (_, issued) = challenge(&app, before).await;
    let (status, out) = sign_in(&app, &signed(&issued, &mut soft, ORIGIN)).await;
    assert_eq!(
        (status, out["principal"].clone()),
        (200, json!("challenge-laptop"))
    );
    refresh().await;
    assert!(signed_in(&app, before).await);

    // By hand in the bank, so its browser's own row is left alone.
    c.batch_execute("UPDATE principals SET revoked_at = 1 WHERE principal = 'challenge-laptop'")
        .await
        .unwrap();
    refresh().await;
    assert!(!signed_in(&app, before).await);
    let (_, issued) = challenge(&app, after).await;
    let (status, out) = sign_in(&app, &signed(&issued, &mut soft, ORIGIN)).await;
    assert_eq!(
        (status, out),
        (
            409,
            json!({"error": "passkey_signin_unavailable", "hint": unavailable_hint()})
        )
    );
    assert!(!signed_in(&app, after).await);
    assert_eq!(count(&c, SESSIONS_OF, &sha(after)).await, 0);
    forget(&c, &[before]).await;
    c.batch_execute(forget_machine).await.unwrap();
}
