//! What the tools and routes answer to text PostgreSQL cannot store: in a
//! session's title, hint or id, and in a fact sent over REST.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank and one
//! process each.

use super::*;

// A test here makes many calls, and each is a large future. They go on the
// heap, or a debug build runs out of the test thread's stack.
type Call<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + 'a>>;

fn open<'a>(label: &'a str, yaml: &'a str) -> Call<'a, Fixture> {
    Box::pin(super::open(label, yaml))
}

fn start<'a>(f: &'a Fixture, key: &'a str) -> Call<'a, String> {
    Box::pin(super::start(f, key))
}

fn tool<'a>(f: &'a Fixture, name: &'a str, args: Value, own: Option<&'a str>) -> Call<'a, Value> {
    Box::pin(super::tool(f, name, args, own))
}

/// A `POST` and its JSON answer.
fn post<'a>(f: &'a Fixture, path: &'a str, body: Value) -> Call<'a, Value> {
    Box::pin(async move {
        let out = super::http(f, "POST", path, Some(body)).await;
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{path}: {e}: {out}"))
    })
}

async fn id_of(ready: &Ready, key: &str) -> String {
    let ws = ready.write.lock().await;
    let found = ws.log.episodes.iter().rev();
    let found = found.filter(|e| e.session_key.as_deref() == Some(key));
    found.map(|e| e.id.clone()).next().expect(key)
}

/// A session with a note in it, so it is not empty.
async fn note(f: &Fixture, key: &str, text: &str) {
    let out = tool(f, "memory_store", json!({"text": text}), Some(key)).await;
    assert_eq!(out["stored"], true, "{key}: {out}");
}

/// Text that cannot be stored is refused with the field's name before
/// anything changes: the session, its title and its notes stay as they were.
/// A session start with such an id still gets its memory instructions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_session_text_that_cannot_be_stored_is_refused_with_its_field() {
    let side = Side::open().await;
    let f = open("episode-text", YAML).await;
    start(&f, "own").await;
    note(&f, "own", "The pump room floods in March.").await;
    let own = id_of(&f.ready, "own").await;
    let named = tool(
        &f,
        "memory_session_title",
        json!({"title": "Before"}),
        Some("own"),
    )
    .await;
    assert_eq!(named["ok"], true, "{named}");
    let stamps = "SELECT string_agg(episode_title, ',') FROM entries";
    let state = async || {
        let stamps = side.client.query_one(stamps, &[]).await.unwrap();
        let stamps: Option<String> = stamps.get(0);
        (resident(&side, &f.ready).await, side.rows().await, stamps)
    };
    start(&f, "old").await;
    note(&f, "old", "The boiler was replaced last spring.").await;
    let old = id_of(&f.ready, "old").await;
    let body = json!({"session_key": "old", "run_dream": false});
    post(&f, "/api/episode/end", body).await;
    let before = state().await;
    assert!(before.2.as_deref().unwrap().contains("Before"));
    let bad = "a\0b";
    let calls = [
        ("title", "memory_session_title", json!({"title": bad})),
        ("title", "memory_episode_start", json!({"title": bad})),
        (
            "hint",
            "memory_episode_start",
            json!({"title": "Part", "hint": bad}),
        ),
    ];
    for (field, name, args) in calls {
        let out = tool(&f, name, args, Some("own")).await.to_string();
        let why = format!("{field} holds a NUL character");
        assert!(out.contains(&why), "{name}: {out}");
        assert!(out.contains("unstorable_text"), "{name}: {out}");
        assert_eq!(state().await, before, "{name}");
    }
    let routes = [
        ("title", "episodes/rename", json!({"id": own, "title": bad})),
        (
            "session_key",
            "episode/start",
            json!({"session_key": bad, "title": "New"}),
        ),
        (
            "title",
            "episode/start",
            json!({"session_key": "new", "title": bad}),
        ),
        (
            "hint",
            "episode/start",
            json!({"session_key": "new", "hint": bad}),
        ),
    ];
    let merges = [
        (
            "title",
            "episodes/merge",
            json!({"sources": [old.as_str()], "title": bad}),
        ),
        (
            "hint",
            "episodes/merge",
            json!({"sources": [old.as_str()], "title": "Both", "hint": bad}),
        ),
    ];
    for (field, path, body) in routes.into_iter().chain(merges) {
        let out = post(&f, &format!("/api/{path}"), body).await.to_string();
        let why = format!("{field} holds a NUL character");
        assert!(out.contains(&why), "{path}: {out}");
        assert_eq!(state().await, before, "{path}");
    }
    let good = start(&f, "own").await;
    let hook = start(&f, "a%00b").await;
    assert!(
        hook.contains("This session has no episode handle: the session id holds a NUL character"),
        "{hook}"
    );
    assert!(!hook.contains("Session episode:"), "{hook}");
    let instructions = good.split("\n\n").last().unwrap();
    assert!(hook.contains(instructions), "{hook}");
    let path = "/api/hook/session-start?session_id=a%00b&source=resume";
    let resumed = Box::pin(super::http(&f, "GET", path, None)).await;
    assert!(resumed.contains("resumed session"), "{resumed}");
    assert!(!resumed.contains("the episode handle above"), "{resumed}");
    assert_eq!(state().await, before, "the hook");
}

/// `POST /api/facts/set`: the status and the answer.
fn fact<'a>(f: &'a Fixture, body: Value) -> Call<'a, (u16, String)> {
    Box::pin(async move {
        let body = body.to_string();
        let request = crate::http::tests::authed_request("POST", "/api/facts/set", Some(&body));
        let app = axum::extract::State(f.app.clone());
        let response = crate::http::handle(app, request).await;
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    })
}

/// A non-text name must not make the list unreadable. Non-text values
/// retain their existing storage and history behavior.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_fact_over_rest_is_stored_or_refused_with_its_field() {
    let side = Side::open().await;
    let f = open("rest-facts", YAML).await;
    let body = |i: usize| json!({"entity": "Server", "attribute": format!("a {i}"), "value": "x"});
    // Only omission requests deletion of every attribute.
    for i in [1, 2] {
        assert_eq!(fact(&f, body(i)).await.0, 200);
    }
    let forget = "/api/facts/forget";
    let bad = post(&f, forget, json!({"entity":"Server","attribute":null})).await;
    assert!(
        bad["error"]
            .as_str()
            .is_some_and(|e| e.contains("attribute")),
        "{bad}"
    );
    let count: i64 = side
        .client
        .query_one("SELECT count(*) FROM facts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 2);
    assert_eq!(
        post(&f, forget, json!({"entity":"Server"})).await["removed"],
        2
    );

    let tiny: Value = serde_json::from_str("1e-20000").unwrap();
    let taken = [
        (json!(0), "0"),
        (json!(false), "false"),
        (json!(0.0), "0"),
        (json!([]), "{}"),
        (tiny, "0"),
    ];
    let mut n = 0;
    for (sent, stored) in &taken {
        n += 1;
        for field in ["entity", "attribute"] {
            let mut invalid = body(n);
            invalid[field] = sent.clone();
            let (status, out) = fact(&f, invalid).await;
            assert_eq!(status, 400, "{field} {sent}: {out}");
            assert!(out.contains(field) && out.contains("must be text"), "{out}");
        }
        let mut valid = body(n);
        valid["value"] = sent.clone();
        let (status, out) = fact(&f, valid).await;
        assert_eq!(status, 200, "value {sent}: {out}");
        let sql = format!("SELECT value FROM facts WHERE attribute = 'a {n}'");
        let row = side.client.query_one(&sql, &[]).await.unwrap();
        assert_eq!(row.get::<_, String>(0), *stored, "value {sent}");
        // Replaced, so that the history log holds it as well.
        let mut next = body(n);
        next["value"] = json!("another");
        let (status, out) = fact(&f, next).await;
        assert_eq!(status, 200, "after {sent}: {out}");
    }
    let page = Box::pin(super::http(&f, "GET", "/api/facts", None)).await;
    let facts: Value = serde_json::from_str(&page).unwrap();
    assert_eq!(facts["count"], n, "{facts}");
    for row in facts["entries"].as_array().unwrap() {
        assert_eq!(row["entity"], "Server");
        assert_eq!(row["value"], "another");
    }
    let refused = [
        ("entity", json!(null), "entity must be text, not null"),
        ("attribute", json!(null), "attribute must be text, not null"),
        ("value", json!(null), "value must be text, not null"),
        ("value", json!({}), "value must be text, not an object"),
        (
            "value",
            json!({"a": 1}),
            "value must be text, not an object",
        ),
        (
            "entity",
            json!({"a": 1}),
            "entity must be text, not an object",
        ),
        (
            "attribute",
            json!({"a": 1}),
            "attribute must be text, not an object",
        ),
        ("value", json!("a\0b"), "value holds a NUL character"),
        (
            "confidence",
            json!(1e300),
            "confidence 1e300 is out of range",
        ),
    ];
    for (field, sent, why) in refused {
        n += 1;
        let mut sent_body = body(n);
        sent_body[field] = sent;
        let (status, out) = fact(&f, sent_body).await;
        assert_eq!(status, 400, "{why}: {out}");
        assert!(
            out.contains(why) && out.contains("unstorable_text"),
            "{out}"
        );
        n += 1;
        let (status, out) = fact(&f, body(n)).await;
        assert_eq!(status, 200, "after {why}: {out}");
    }
    let snap = f.ready.cortex.snapshot();
    assert!(snap.dirty_slots.is_empty() && !snap.meta_dirty);
}
