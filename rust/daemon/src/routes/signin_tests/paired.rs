//! A second machine, and the browser it signs in, on the test bank: the
//! machine posts its pairing code to `/api/pair` as `pseudolife-mcp pair`
//! does, asks `/api/console/link` for a sign-in link with its own token, and
//! the browser redeems that at `/api/console/session`. The tests check what the
//! scenarios `pairing` and the paired half of `console-signin` of `run.py`
//! check, which CI does not run (part of #2547).
//!
//! What must never happen, and what each test tries: a code that works
//! twice, late, at another address or for another machine; a revoked machine
//! that still gets in, itself or through a browser; and a refusal that tells
//! an outsider which of these it was.

use super::*;
use crate::principals::Refresher;

const NOW: &str = "EXTRACT(EPOCH FROM clock_timestamp())::double precision";

type Answer = (u16, HeaderMap, Vec<u8>);

/// Forget every machine named `{tag}...` with its codes and browsers.
async fn clean(c: &tokio_postgres::Client, tag: &str) {
    for table in ["principals", "console_sessions", "console_signin_codes"] {
        c.execute(
            &format!("DELETE FROM {table} WHERE principal LIKE $1"),
            &[&format!("{tag}%")],
        )
        .await
        .unwrap();
    }
}

/// The row `pseudolife-mcp invite <name>` leaves (`invite_db.rs`): a new
/// machine, a new code for a paired one (`--replace`), or a revoked one
/// asked back, which loses its old token.
async fn invite(c: &tokio_postgres::Client, name: &str, code: &str) {
    c.execute(
        &format!(
            "INSERT INTO principals AS p \
             (principal, tier, board, code_hash, code_expires_at, created_at) \
             VALUES ($1, 'core', TRUE, $2, {NOW} + 600, {NOW}) \
             ON CONFLICT (principal) DO UPDATE SET code_hash = EXCLUDED.code_hash, \
             code_expires_at = EXCLUDED.code_expires_at, paired_code_hash = NULL, \
             token_hash = CASE WHEN p.revoked_at IS NULL THEN p.token_hash END, \
             paired_at = CASE WHEN p.revoked_at IS NULL THEN p.paired_at END, revoked_at = NULL"
        ),
        &[&name, &sha(&code.replace('-', ""))],
    )
    .await
    .unwrap();
}

/// `pseudolife-mcp pair`'s request (`pairing/pair.rs`, `post_pair`): the code
/// and the SHA-256 of the token the machine keeps to itself.
async fn pair(app: &Arc<App>, code: &str, token: &str) -> Answer {
    let request = Request::builder()
        .method("POST")
        .uri("/api/pair")
        .header("content-type", "application/json")
        .body(Body::from(format!(
            "{{\"code\": \"{code}\", \"token_sha256\": \"{}\"}}",
            sha(token)
        )))
        .unwrap();
    call(app, request).await
}

/// What a code that was never issued gets: the answer every other refusal
/// has to equal, headers included.
async fn pair_unknown(app: &Arc<App>) -> Answer {
    let answer = pair(app, "ZZZZ-ZZZZ-ZZZZ", "paired-unknown-code-token").await;
    assert_eq!(
        (answer.0, answer.2.as_slice()),
        (400, &br#"{"error": "pairing_refused"}"#[..])
    );
    answer
}

/// The same for a sign-in code.
async fn redeem_unknown(app: &Arc<App>) -> Answer {
    let body = redeem_body("ZZZZ-ZZZZ-ZZZZ", "paired-unknown-code-browser");
    let answer = call(app, signin(Some(ORIGIN), JS, &body)).await;
    assert_eq!(
        (answer.0, answer.2.as_slice()),
        (400, &br#"{"error": "signin_refused"}"#[..])
    );
    answer
}

/// The daemon's next look at the bank (every 10 s): machines and browsers.
async fn refresh(dsn: &str, app: &Arc<App>) {
    let mut refresher =
        Refresher::new(dsn.into(), app.store.clone(), vec![]).with_sessions(app.sessions.clone());
    assert!(refresher.refresh_once().await);
}

/// Whether the daemon lets `token` read: 404 for a path it does not have, or
/// the gate's 401.
async fn admitted(app: &Arc<App>, token: &str) -> bool {
    match call(app, bearer("GET", "/api/nope", token, None)).await.0 {
        404 => true,
        401 => false,
        other => panic!("neither admitted nor refused: {other}"),
    }
}

/// `table`'s rows where `column` is `key`, whole, as JSON.
async fn rows(c: &tokio_postgres::Client, table: &str, column: &str, key: &str) -> Vec<Value> {
    c.query(
        &format!("SELECT to_jsonb(t) FROM {table} t WHERE {column} = $1"),
        &[&key],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// A daemon on the test bank with `name` paired through the route: its bank,
/// a connection to it, the daemon.
async fn paired_app(
    name: &str,
    code: &str,
    token: &str,
) -> (String, tokio_postgres::Client, Arc<App>) {
    let (dsn, c, _t) = test_bank().await;
    clean(&c, name).await;
    let app = app_with(&dsn, Some(ENV_TOKEN), vec![], true);
    refresh(&dsn, &app).await;
    invite(&c, name, code).await;
    let (status, _, out) = pair(&app, code, token).await;
    assert_eq!(status, 200, "{}", json_of(&out));
    (dsn, c, app)
}

/// `pseudolife-mcp console` on the machine that holds `token`.
async fn link(app: &Arc<App>, token: &str) -> (u16, Value) {
    let body = json!({"origin": ORIGIN}).to_string();
    let request = bearer("POST", "/api/console/link", token, Some(&body));
    let (status, _, out) = call(app, request).await;
    (status, json_of(&out))
}

/// Sign the browser holding `browser` in through the machine holding
/// `machine`; its session id.
async fn sign_in(app: &Arc<App>, machine: &str, browser: &str) -> String {
    let (status, issued) = link(app, machine).await;
    assert_eq!(status, 200, "{issued}");
    let body = redeem_body(issued["code"].as_str().unwrap(), browser);
    let (status, _, out) = call(app, signin(Some(ORIGIN), JS, &body)).await;
    let signed = json_of(&out);
    assert_eq!(status, 200, "{signed}");
    signed["session_id"].as_str().unwrap().to_string()
}

// -- pairing ---------------------------------------------------------------------

/// A code pairs the machine that redeems it: at once, for good, and with
/// only hashes in the bank. That machine may ask again after a lost answer,
/// for ten minutes; no other machine gets in on the code.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_a_code_pairs_the_machine_that_redeems_it_and_no_other() {
    let (dsn, c, _t) = test_bank().await;
    let (name, code) = ("paired-once", "0NCE-0NCE-0NCE");
    let (laptop, other) = ("paired-once-laptop-token", "paired-once-other-token");
    clean(&c, name).await;
    // A test bank may have no id yet; this one is taken away again below.
    let lent = c
        .execute(
            "INSERT INTO meta (key, value) VALUES ($1, '\"paired-bank\"'::jsonb) \
             ON CONFLICT (key) DO NOTHING",
            &[&crate::storage::BANK_ID_META_KEY],
        )
        .await
        .unwrap();
    let app = app_with(&dsn, Some(ENV_TOKEN), vec![], true);
    refresh(&dsn, &app).await;
    let bank_id: Value = c
        .query_one(
            "SELECT value FROM meta WHERE key = $1",
            &[&crate::storage::BANK_ID_META_KEY],
        )
        .await
        .unwrap()
        .get(0);
    let bank = crate::principals::bank_fingerprint(Some(&bank_id)).expect("the bank has an id");
    invite(&c, name, code).await;
    assert!(!admitted(&app, laptop).await, "not paired yet");

    let paired = pair(&app, code, laptop).await;
    assert_eq!(
        (paired.0, json_of(&paired.2)),
        (
            200,
            json!({"principal": name, "tier": "core", "bank": bank})
        )
    );
    assert!(admitted(&app, laptop).await, "at once, before any refresh");
    refresh(&dsn, &app).await;
    assert!(admitted(&app, laptop).await, "and from the bank");
    let row = rows(&c, "principals", "principal", name).await.remove(0);
    assert_eq!(
        (
            row["token_hash"].clone(),
            row["code_hash"].clone(),
            row["code_expires_at"].clone()
        ),
        (json!(sha(laptop)), Value::Null, Value::Null)
    );
    let text = row.to_string();
    for plain in [laptop, code, &code.replace('-', "")] {
        assert!(!text.contains(plain), "{plain} stored in {text}");
    }

    // The answer was lost: the same machine asks again and is told the same.
    assert_eq!(pair(&app, code, laptop).await, paired);
    // Another machine with the spent code.
    let unknown = pair_unknown(&app).await;
    assert_eq!(pair(&app, code, other).await, unknown);
    assert!(!admitted(&app, other).await);
    refresh(&dsn, &app).await;
    assert!(!admitted(&app, other).await);
    assert!(admitted(&app, laptop).await, "the laptop keeps its pairing");
    // Ten minutes on, the code is dead for the laptop too, its pairing not.
    c.execute(
        "UPDATE principals SET paired_at = paired_at - 601 WHERE principal = $1",
        &[&name],
    )
    .await
    .unwrap();
    assert_eq!(pair(&app, code, laptop).await, unknown);
    refresh(&dsn, &app).await;
    assert!(admitted(&app, laptop).await);
    assert_eq!(
        (app.pair_limiter.attempts(), app.pair_limiter.in_flight()),
        (3, 0),
        "the three refusals count, the two successes do not"
    );
    if lent == 1 {
        c.execute(
            "DELETE FROM meta WHERE key = $1",
            &[&crate::storage::BANK_ID_META_KEY],
        )
        .await
        .unwrap();
    }
    clean(&c, name).await;
}

/// A code that is late, whose machine was revoked, whose name is reserved,
/// or that comes with a token another machine holds pairs nothing and stays
/// as it was. The answer is an unknown code's, to the byte. With that one
/// thing put right the same request pairs, so nothing else refused it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_a_dead_code_pairs_nothing_and_the_answer_does_not_say_why() {
    let (dsn, c, _t) = test_bank().await;
    let (name, code, token) = ("paired-dead", "DEAD-DEAD-DEAD", "paired-dead-token");
    let held = format!(
        "INSERT INTO principals (principal, token_hash, board, created_at, paired_at) \
         VALUES ('paired-dead-holder', '{}', TRUE, 0, 0)",
        sha(token)
    );
    let cases = [
        (
            "expired",
            format!("UPDATE principals SET code_expires_at = {NOW} - 1 WHERE principal = '{name}'"),
            format!(
                "UPDATE principals SET code_expires_at = {NOW} + 600 WHERE principal = '{name}'"
            ),
        ),
        (
            // `revoke` clears the code as well; a row revoked by hand keeps it.
            "revoked, its code still there",
            format!("UPDATE principals SET revoked_at = {NOW} WHERE principal = '{name}'"),
            format!("UPDATE principals SET revoked_at = NULL WHERE principal = '{name}'"),
        ),
        (
            // One list (`excluded_names`) holds the reserved names and those
            // of the environment's tokens.
            "a name no code may take",
            format!("UPDATE principals SET principal = 'maintainer' WHERE principal = '{name}'"),
            format!("UPDATE principals SET principal = '{name}' WHERE principal = 'maintainer'"),
        ),
        (
            "a token another machine holds",
            held,
            "DELETE FROM principals WHERE principal = 'paired-dead-holder'".to_string(),
        ),
    ];
    for (what, harm, mend) in cases {
        clean(&c, name).await;
        c.batch_execute("DELETE FROM principals WHERE principal = 'maintainer'")
            .await
            .unwrap();
        invite(&c, name, code).await;
        c.batch_execute(&harm).await.unwrap();
        let app = app_with(&dsn, Some(ENV_TOKEN), vec![], true);
        refresh(&dsn, &app).await;
        let code_hash = sha(&code.replace('-', ""));
        let before = rows(&c, "principals", "code_hash", &code_hash).await;
        assert_eq!(before.len(), 1, "{what}: the code is there to be redeemed");
        let holder = app.store.lookup(&sha(token));
        assert_eq!(
            pair(&app, code, token).await,
            pair_unknown(&app).await,
            "{what}"
        );
        assert_eq!(
            rows(&c, "principals", "code_hash", &code_hash).await,
            before,
            "{what}: the refusal changed the row"
        );
        assert_eq!(app.store.lookup(&sha(token)), holder, "{what}");
        refresh(&dsn, &app).await;
        assert_eq!(app.store.lookup(&sha(token)), holder, "{what}: later");

        c.batch_execute(&mend).await.unwrap();
        let (status, _, out) = pair(&app, code, token).await;
        assert_eq!(
            (status, json_of(&out)["principal"].clone()),
            (200, json!(name)),
            "{what}: put right, the same request pairs"
        );
        refresh(&dsn, &app).await;
        assert_eq!(
            app.store.lookup(&sha(token)).as_deref(),
            Some(name),
            "{what}: put right"
        );
    }
    clean(&c, name).await;
}

/// Two machines post one code at the same moment: the invited row stays
/// locked until both wait for it, so they do meet, and one is paired.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_two_machines_racing_for_one_code_pair_one() {
    let (dsn, c, _t) = test_bank().await;
    let (name, code) = ("paired-race", "RACE-RACE-RACE");
    let tokens = ["paired-race-token-a", "paired-race-token-b"];
    clean(&c, name).await;
    let app = app_with(&dsn, Some(ENV_TOKEN), vec![], true);
    refresh(&dsn, &app).await;
    invite(&c, name, code).await;
    let (lock, lt, holder) = hold_row(
        &dsn,
        "SELECT 1 FROM principals WHERE code_hash = $1 FOR UPDATE",
        &sha(&code.replace('-', "")),
    )
    .await;
    let release = async {
        crate::console_sessions::tests::until_blocked(&c, holder, 2).await;
        lock.batch_execute("COMMIT").await.unwrap();
    };
    let (a, b, ()) = tokio::join!(
        pair(&app, code, tokens[0]),
        pair(&app, code, tokens[1]),
        release
    );
    drop(lock);
    let _ = lt.await;
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [200, 400]);
    let (winner, loser, refusal) = if a.0 == 200 {
        (tokens[0], tokens[1], b)
    } else {
        (tokens[1], tokens[0], a)
    };
    assert_eq!(refusal, pair_unknown(&app).await);
    for when in ["at once", "from the bank"] {
        assert!(admitted(&app, winner).await, "{when}");
        assert!(!admitted(&app, loser).await, "{when}");
        refresh(&dsn, &app).await;
    }
    clean(&c, name).await;
}

// -- the browser a paired machine signs in ------------------------------------------

/// A paired machine's link signs a browser in as that machine, never as the
/// operator: it reads, changes no settings, and neither sees nor ends the
/// operator's browser. A daemon that starts later still knows it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_a_paired_machine_signs_a_browser_in_as_itself() {
    let (name, machine) = ("paired-link", "paired-link-machine-token");
    let (dsn, c, app) = paired_app(name, "1111-2222-3333", machine).await;
    let (browser, operators) = ("paired-link-browser", "paired-link-operators-browser");
    c.execute(
        "DELETE FROM console_sessions WHERE token_hash = $1",
        &[&sha(operators)],
    )
    .await
    .unwrap();

    let (status, issued) = link(&app, machine).await;
    assert_eq!((status, issued["principal"].clone()), (200, json!(name)));
    let code = issued["code"].as_str().unwrap();
    assert_eq!(
        issued["url"],
        json!(format!("{ORIGIN}/ui/#/signin?code={code}"))
    );
    let issuer = |row: &Value| {
        (
            row["principal"].clone(),
            row["source"].clone(),
            row["issuer"].clone(),
        )
    };
    let machines = (json!(name), json!("store"), json!(sha(machine)));
    let code_hash = sha(&code.replace('-', ""));
    let stored = rows(&c, "console_signin_codes", "code_hash", &code_hash).await;
    assert_eq!(issuer(&stored[0]), machines);

    let body = redeem_body(code, browser);
    let (status, _, out) = call(&app, signin(Some(ORIGIN), JS, &body)).await;
    let signed = json_of(&out);
    assert_eq!((status, signed["principal"].clone()), (200, json!(name)));
    let sid = signed["session_id"].as_str().unwrap().to_string();
    let stored = rows(&c, "console_sessions", "token_hash", &sha(browser)).await;
    assert_eq!(issuer(&stored[0]), machines);
    assert_eq!(stored[0]["method"], "link");
    assert!(admitted(&app, browser).await, "at once");
    let (status, _, out) = call(&app, bearer("POST", "/api/config", browser, None)).await;
    assert_eq!(
        (status, json_of(&out)),
        (403, json!({"error": "operator_principal_required"}))
    );

    // The operator's own browser is none of this machine's business.
    let theirs = sign_in(&app, ENV_TOKEN, operators).await;
    let listed = async |token: &str| {
        let request = bearer("GET", "/api/console/sessions", token, None);
        let (status, _, out) = call(&app, request).await;
        assert_eq!(status, 200);
        let listed = json_of(&out);
        let ids: Vec<(String, bool)> = listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["session_id"].as_str().unwrap().to_string(),
                    s["current"].as_bool().unwrap(),
                )
            })
            .collect();
        (listed["operator"].as_bool().unwrap(), ids)
    };
    let revoke = async |token: &str, sid: &str| {
        let body = json!({"session_id": sid}).to_string();
        let request = bearer("POST", "/api/console/sessions/revoke", token, Some(&body));
        let (status, _, out) = call(&app, request).await;
        (status, json_of(&out))
    };
    assert_eq!(listed(browser).await, (false, vec![(sid.clone(), true)]));
    assert_eq!(listed(machine).await, (false, vec![(sid.clone(), false)]));
    let (operator, all) = listed(ENV_TOKEN).await;
    assert!(operator);
    assert!(all.contains(&(sid.clone(), false)) && all.contains(&(theirs.clone(), false)));
    for token in [browser, machine] {
        assert_eq!(
            revoke(token, &theirs).await,
            (200, json!({"revoked": false}))
        );
    }
    assert!(admitted(&app, operators).await, "still signed in");

    let restarted = app_with(&dsn, Some(ENV_TOKEN), vec![], true);
    refresh(&dsn, &restarted).await;
    assert!(admitted(&restarted, browser).await, "after a restart");
    assert_eq!(revoke(machine, &sid).await, (200, json!({"revoked": true})));
    assert!(!admitted(&app, browser).await, "the machine signed it out");
    c.execute(
        "DELETE FROM console_sessions WHERE token_hash = $1",
        &[&sha(operators)],
    )
    .await
    .unwrap();
    clean(&c, name).await;
}

/// A sign-in code that is late, tried at another address, or whose machine
/// was revoked or paired anew signs no browser in and stays unspent. The
/// answer is an unknown code's, to the byte. With that one thing put right
/// the same browser signs in, and then the code is spent for any other.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_a_paired_machines_dead_link_signs_nobody_in_and_the_answer_does_not_say_why() {
    let (name, machine) = ("paired-stale", "paired-stale-machine-token");
    let (dsn, c, _) = paired_app(name, "4444-5555-6666", machine).await;
    let row = |set: String| format!("UPDATE principals SET {set} WHERE principal = '{name}'");
    let late = |set: &str| {
        format!("UPDATE console_signin_codes SET expires_at = {set} WHERE principal = '{name}'")
    };
    let cases = [
        (
            "expired",
            late(&format!("{NOW} - 1")),
            ORIGIN,
            late(&format!("{NOW} + 300")),
        ),
        (
            "another address",
            String::new(),
            "http://127.0.0.1:9999",
            String::new(),
        ),
        (
            "another host",
            String::new(),
            "https://bank.example.com",
            String::new(),
        ),
        (
            "the machine revoked",
            row(format!("revoked_at = {NOW}")),
            ORIGIN,
            row("revoked_at = NULL".into()),
        ),
        (
            "the machine paired anew",
            row(format!("token_hash = '{}'", sha("paired-stale-newer"))),
            ORIGIN,
            row(format!("token_hash = '{}'", sha(machine))),
        ),
    ];
    for (i, (what, harm, origin, mend)) in cases.into_iter().enumerate() {
        let app = app_with(&dsn, Some(ENV_TOKEN), vec![], true);
        refresh(&dsn, &app).await;
        let (status, issued) = link(&app, machine).await;
        assert_eq!(status, 200, "{what}: {issued}");
        let code = issued["code"].as_str().unwrap();
        let code_hash = sha(&code.replace('-', ""));
        c.batch_execute(&harm).await.unwrap();
        refresh(&dsn, &app).await;
        let before = rows(&c, "console_signin_codes", "code_hash", &code_hash).await;
        assert_eq!((before.len(), &before[0]["used_at"]), (1, &Value::Null));

        let browser = format!("paired-stale-browser-{i}");
        let body = redeem_body(code, &browser);
        assert_eq!(
            call(&app, signin(Some(origin), JS, &body)).await,
            redeem_unknown(&app).await,
            "{what}"
        );
        assert_eq!(
            rows(&c, "console_signin_codes", "code_hash", &code_hash).await,
            before,
            "{what}: the refusal changed the code"
        );
        let sessions = rows(&c, "console_sessions", "token_hash", &sha(&browser)).await;
        assert!(sessions.is_empty(), "{what}: {sessions:?}");
        assert!(!admitted(&app, &browser).await, "{what}");

        c.batch_execute(&mend).await.unwrap();
        refresh(&dsn, &app).await;
        let (status, _, out) = call(&app, signin(Some(ORIGIN), JS, &body)).await;
        assert_eq!(status, 200, "{what}: put right: {}", json_of(&out));
        assert!(admitted(&app, &browser).await, "{what}: put right");
        // Spent now. Another browser, since one token signs in once anyway.
        let second = format!("paired-stale-second-{i}");
        assert_eq!(
            call(&app, signin(Some(ORIGIN), JS, &redeem_body(code, &second))).await,
            redeem_unknown(&app).await,
            "{what}: spent"
        );
        assert!(!admitted(&app, &second).await, "{what}: spent");
    }
    clean(&c, name).await;
}

/// A machine paired anew or revoked takes its browsers with it, in the bank
/// and in the daemon, and neither its old code nor a new invitation under
/// the same name brings them back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_a_machine_paired_anew_or_revoked_takes_its_browsers_with_it() {
    let name = "paired-gone";
    let codes = ["7777-0000-0001", "7777-0000-0002", "7777-0000-0003"];
    let machines = [
        "paired-gone-machine-1",
        "paired-gone-machine-2",
        "paired-gone-machine-3",
    ];
    let browsers = [
        "paired-gone-browser-1",
        "paired-gone-browser-2",
        "paired-gone-browser-3",
    ];
    let (dsn, c, app) = paired_app(name, codes[0], machines[0]).await;
    let ended = async |browser: &str| {
        let row = rows(&c, "console_sessions", "token_hash", &sha(browser)).await;
        !row[0]["revoked_at"].is_null()
    };
    sign_in(&app, machines[0], browsers[0]).await;
    assert!(admitted(&app, browsers[0]).await);

    // Paired anew (`invite --replace`): the old token and its browser are out
    // with the answer, before any refresh.
    invite(&c, name, codes[1]).await;
    refresh(&dsn, &app).await;
    assert!(
        admitted(&app, machines[0]).await && admitted(&app, browsers[0]).await,
        "an invitation ends nothing"
    );
    assert_eq!(pair(&app, codes[1], machines[1]).await.0, 200);
    assert!(!admitted(&app, machines[0]).await);
    assert!(!admitted(&app, browsers[0]).await);
    assert!(ended(browsers[0]).await, "in the bank too");
    sign_in(&app, machines[1], browsers[1]).await;
    refresh(&dsn, &app).await;
    assert!(admitted(&app, machines[1]).await && admitted(&app, browsers[1]).await);
    assert!(!admitted(&app, machines[0]).await && !admitted(&app, browsers[0]).await);

    // Revoked on the daemon's host, by the daemon's own copy of what
    // `pseudolife-mcp invite --revoke` writes: out with the daemon's next look.
    let (mut host, _ht) = db_connect(&dsn).await;
    assert!(crate::principals::revoke(&mut host, name).await.unwrap());
    refresh(&dsn, &app).await;
    assert!(!admitted(&app, machines[1]).await);
    assert!(!admitted(&app, browsers[1]).await);
    assert!(ended(browsers[1]).await, "in the bank too");
    assert_eq!(link(&app, machines[1]).await.0, 401, "no new link either");
    assert_eq!(
        pair(&app, codes[1], machines[1]).await,
        pair_unknown(&app).await,
        "asking again with the code that paired it does not undo it"
    );
    assert!(!admitted(&app, machines[1]).await);

    // The name is invited again: a new machine, nobody old.
    invite(&c, name, codes[2]).await;
    assert_eq!(pair(&app, codes[2], machines[2]).await.0, 200);
    sign_in(&app, machines[2], browsers[2]).await;
    refresh(&dsn, &app).await;
    assert!(admitted(&app, machines[2]).await && admitted(&app, browsers[2]).await);
    for old in [machines[0], machines[1], browsers[0], browsers[1]] {
        assert!(!admitted(&app, old).await, "{old} came back");
    }

    // Revoked by hand in the bank, the browser's own row left alone.
    c.execute(
        &format!("UPDATE principals SET revoked_at = {NOW} WHERE principal = $1"),
        &[&name],
    )
    .await
    .unwrap();
    refresh(&dsn, &app).await;
    assert!(!ended(browsers[2]).await);
    assert!(!admitted(&app, machines[2]).await && !admitted(&app, browsers[2]).await);
    clean(&c, name).await;
}
