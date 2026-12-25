//! A note saved into a full first band, on a disposable bank with the offline
//! embedder: the older note goes only with the commit that saves the new one,
//! in memory as in PostgreSQL. A note that cannot be saved removes nothing.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each.

use std::pin::Pin;
use std::time::Duration;

use serde_json::{Value, json};

use super::gate_tests::{
    Fixture, Who, count, execute, fixture_dsn, open, resident_texts, stored_texts, try_call,
};

/// The note a full band drops first.
pub(crate) const CHEAPEST: &str = "A thinking trace, the cheapest to lose.";

/// A tool call. On the heap, or many of them outgrow a debug test's stack.
fn call<'a>(
    f: &'a Fixture,
    tool: &'a str,
    args: Value,
) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + 'a>> {
    Box::pin(try_call(&f.app, tool, args, Who::default()))
}

/// A service whose one band holds three notes and is full.
pub(crate) async fn full(label: &str) -> Fixture {
    let f = open(
        label,
        "memory:\n  miras:\n    preset: custom\n    bands:\n      - name: flat\n        max_entries: 3\n",
    )
    .await;
    for (text, source) in [
        (CHEAPEST, "llm_thinking"),
        ("The deploy checklist has nine steps.", "agent"),
        ("Tokens are rotated every month.", "agent"),
    ] {
        let args = json!({"text": text, "source": source});
        assert_eq!(
            call(&f, "memory_store", args).await.unwrap()["stored"],
            true
        );
    }
    f
}

/// What a save changes: the notes, the drops counted in the bank and in this
/// process, and what the next save reads.
#[derive(Debug, PartialEq)]
pub(crate) struct State {
    pub notes: Vec<String>,
    pub drops: (i64, i64),
    surprises: usize,
    saves: u64,
    anchor: Option<String>,
}

/// The drops counted in the bank.
async fn counted(f: &Fixture) -> i64 {
    count(
        &f.ready,
        "SELECT COALESCE((SELECT (value->>'count')::bigint FROM meta \
         WHERE key = 'capacity_true_drops'), 0)",
    )
    .await
}

/// The state now, the same notes in memory as in PostgreSQL.
pub(crate) async fn state(f: &Fixture) -> State {
    let mut notes = resident_texts(&f.ready);
    let mut stored = stored_texts(&f.ready).await;
    notes.sort();
    stored.sort();
    assert_eq!(notes, stored, "memory and PostgreSQL hold the same notes");
    let stats = call(f, "memory_stats", json!({})).await.unwrap();
    let ws = f.ready.write.lock().await;
    State {
        notes,
        drops: (counted(f).await, stats["true_drops"].as_i64().unwrap()),
        surprises: ws.surprise_history.values().map(Vec::len).sum(),
        saves: ws.interaction_count,
        anchor: ws.last_entity_seen.clone(),
    }
}

/// The next save drops exactly the cheapest note.
pub(crate) async fn next_save_drops_one(f: &Fixture, before: &State) {
    let next = "The next note, which can be saved.";
    let out = call(f, "memory_store", json!({"text": next}))
        .await
        .unwrap();
    assert_eq!(out["stored"], true, "{out}");
    let mut want = before.notes.clone();
    want.retain(|n| n != CHEAPEST);
    want.push(next.into());
    want.sort();
    let after = state(f).await;
    assert_eq!(after.notes, want);
    assert_eq!(after.drops, (before.drops.0 + 1, before.drops.1 + 1));
    assert_eq!(after.saves, before.saves + 1);
}

/// 3,000 bytes of lower-case letters that no compressor shortens.
fn random_text() -> String {
    let mut x = 23_u64;
    (0..3000)
        .map(|_| {
            // xorshift64
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            char::from(b'a' + u8::try_from(x % 26).unwrap())
        })
        .collect()
}

async fn post(f: &Fixture, path: &str, body: Value) -> (u16, String) {
    let request = crate::http::tests::authed_request("POST", path, Some(&body.to_string()));
    let answer = crate::http::handle(axum::extract::State(f.app.clone()), request).await;
    let status = answer.status().as_u16();
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
    (status, String::from_utf8(body.unwrap().to_vec()).unwrap())
}

/// Text that cannot be stored is refused with its field, from every call that
/// saves a note, and the full band keeps what it held.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_note_that_cannot_be_stored_is_refused_and_removes_nothing() {
    let f = full("save-refused").await;
    let before = state(&f).await;
    let (bad, long) = ("a\0b", random_text());
    let new = |extra: Value| {
        let mut args = json!({"replaces": [CHEAPEST], "new_text": "My editor type is neovim."});
        let extra = extra.as_object().unwrap().clone();
        args.as_object_mut().unwrap().extend(extra);
        args
    };
    let calls = [
        ("memory_store", json!({"text": bad}), "text"),
        (
            "memory_store",
            json!({"text": "fine", "source": bad}),
            "source",
        ),
        (
            "memory_store",
            json!({"text": "fine", "source": long}),
            "source",
        ),
        (
            "memory_store",
            json!({"text": "fine", "tags": ["ok", bad]}),
            "tags",
        ),
        (
            "memory_supersede",
            json!({"old_text": CHEAPEST, "new_text": bad}),
            "new_text",
        ),
        (
            "memory_consolidate",
            new(json!({"new_text": bad})),
            "new_text",
        ),
        ("memory_consolidate", new(json!({"source": bad})), "source"),
        ("memory_consolidate", new(json!({"source": long})), "source"),
        (
            "memory_consolidate",
            new(json!({"tags": ["ok", bad]})),
            "tags",
        ),
    ];
    for (tool, args, field) in calls {
        let told = call(&f, tool, args.clone()).await.expect_err(tool);
        let told = told.as_str().unwrap();
        assert!(told.contains("unstorable_text"), "{tool} {field}: {told}");
        let named = format!("param: Some(String(\"{field}\"))");
        assert!(told.contains(&named), "{tool} {field}: {told}");
        let advice = if args["source"] == json!(long) {
            "Shorten it"
        } else {
            "Remove it and send the call again."
        };
        assert!(told.contains(advice), "{tool} {field}: {told}");
        assert!(told.len() < 500, "{tool} {field}: {} bytes", told.len());
        assert_eq!(state(&f).await, before, "{tool} {field}");
    }
    for (path, body, field) in [
        (
            "/api/supersede",
            json!({"old_text": CHEAPEST, "new_text": bad}),
            "new_text",
        ),
        ("/api/consolidate", new(json!({"tags": [bad]})), "tags"),
    ] {
        let (status, told) = Box::pin(post(&f, path, body)).await;
        assert_eq!(status, 400, "{path}: {told}");
        let named = format!("unstorable_text: {field} holds a NUL character");
        assert!(told.contains(&named), "{path}: {told}");
        assert_eq!(state(&f).await, before, "{path}");
    }
    assert!(!crate::txn::commit_outcome_unknown());

    // A long source that fits once compressed is stored, as before.
    let source = "one long source ".repeat(1000);
    let args = json!({"text": CHEAPEST, "source": source});
    let out = call(&f, "memory_store", args).await.unwrap();
    assert_eq!(out["stored"], true, "{out}");
    let after = state(&f).await;
    assert_eq!(
        after.notes, before.notes,
        "one dropped, one of the same text saved"
    );
    assert_eq!(after.drops, (1, 1));
}

/// Whatever fails, the insert, the older note's delete or the commit itself,
/// the older note stays in memory and in PostgreSQL and no drop is counted.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_save_that_fails_keeps_the_older_note() {
    let f = full("save-fails").await;
    execute(
        &f.ready,
        "ALTER TABLE entries ADD CONSTRAINT fixture_insert CHECK (text NOT LIKE '%no insert%'); \
         CREATE FUNCTION fixture_fail() RETURNS trigger LANGUAGE plpgsql \
         AS $$ BEGIN RAISE EXCEPTION 'fixture: refused at commit'; END $$; \
         CREATE CONSTRAINT TRIGGER fixture_commit AFTER INSERT ON entries \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
         WHEN (NEW.text LIKE '%no commit%') EXECUTE FUNCTION fixture_fail()",
    )
    .await;
    let before = state(&f).await;
    for (text, at_commit) in [
        ("My editor type is neovim, no insert.", false),
        ("My editor type is neovim, no commit.", true),
    ] {
        for (tool, args) in [
            ("memory_store", json!({"text": text})),
            (
                "memory_supersede",
                json!({"old_text": CHEAPEST, "new_text": text}),
            ),
        ] {
            let told = call(&f, tool, args).await.expect_err(text);
            assert!(told.as_str().unwrap().contains("Internal("), "{told}");
            assert_eq!(crate::txn::commit_outcome_unknown(), at_commit, "{tool}");
            assert_eq!(resident_texts(&f.ready).len(), 3, "{tool} {text}");
            // After a failed commit the next call reads the bank again.
            f.svc.ensure_init().await.unwrap();
            assert!(!crate::txn::commit_outcome_unknown());
            assert_eq!(state(&f).await, before, "{tool} {text}");
        }
    }
    execute(
        &f.ready,
        "ALTER TABLE meta ADD CONSTRAINT fixture_drop CHECK (key <> 'capacity_true_drops')",
    )
    .await;
    let args = json!({"text": "The older note cannot be dropped."});
    call(&f, "memory_store", args).await.expect_err("no delete");
    assert_eq!(state(&f).await, before);
    execute(&f.ready, "ALTER TABLE meta DROP CONSTRAINT fixture_drop").await;
    next_save_drops_one(&f, &before).await;
}

/// A drop that committed without its answer is not counted again by the save
/// that chose the same note.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_drop_that_was_committed_is_counted_once() {
    let f = full("save-counted").await;
    execute(
        &f.ready,
        "DELETE FROM entries WHERE source = 'llm_thinking'; \
         INSERT INTO meta (key, value) VALUES ('capacity_true_drops', '{\"count\": 1}')",
    )
    .await;
    let args = json!({"text": "The next note, which can be saved."});
    call(&f, "memory_store", args).await.unwrap();
    assert_eq!(counted(&f).await, 1);
    assert!(!resident_texts(&f.ready).iter().any(|n| n == CHEAPEST));
}

/// While the new note is being saved the resident bank holds the older one,
/// and not the new one; afterwards exactly one was dropped.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_older_note_stays_until_the_new_one_is_saved() {
    let f = full("save-order").await;
    let before = state(&f).await;
    let held = resident_texts(&f.ready);
    let config = crate::storage::parse_dsn(&fixture_dsn()).unwrap();
    let (side, _task) = crate::storage::connect(&config, Duration::from_secs(10))
        .await
        .unwrap();
    // The save's transaction waits here, its delete done.
    side.batch_execute("BEGIN; LOCK TABLE meta IN SHARE MODE")
        .await
        .unwrap();
    let during = async {
        let waits = "SELECT EXISTS (SELECT 1 FROM pg_locks w JOIN pg_locks h ON h.pid = w.pid \
             WHERE NOT w.granted AND w.relation = 'meta'::regclass AND h.granted \
             AND h.relation = 'entries'::regclass AND h.mode = 'RowExclusiveLock')";
        while !side.query_one(waits, &[]).await.unwrap().get::<_, bool>(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let found = resident_texts(&f.ready);
        side.batch_execute("ROLLBACK").await.unwrap();
        found
    };
    let during = tokio::time::timeout(Duration::from_secs(30), during);
    let (found, ()) = tokio::join!(during, next_save_drops_one(&f, &before));
    assert_eq!(found.expect("the save reaches its delete"), held);
}
