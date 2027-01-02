//! Whole dream passes with text the bank cannot store: what is saved, and
//! what is counted, with the field and the note.

use std::io::{Read, Write};

use super::super::*;
use super::{fixture_service, store_note};

const ALPHA: &str =
    "Alpha Server moved to the north region on 12 January 2026, behind the balancer.";
const BETA: &str = "Tomatoes went into the second garden bed beside the basil this week.";

fn caller() -> Caller {
    Caller {
        header_session: None,
        transport_session: None,
    }
}

/// A model on a loopback port that answers the claims prompt with `claims`,
/// the lessons prompt with `lessons` and every other one with nothing.
pub(crate) fn model(claims: Value, lessons: Value) -> Extractor {
    model_with(move |_| (200, claims.clone()), lessons)
}

/// A model that reads every memory and finds nothing to keep.
pub(crate) fn finds_nothing() -> Extractor {
    model(json!({"claims": []}), json!({"lessons": []}))
}

#[path = "retry_tests.rs"]
mod retry;

#[path = "unread_tests.rs"]
mod unread;

fn model_with(
    mut claims: impl FnMut(&str) -> (u16, Value) + Send + 'static,
    lessons: Value,
) -> Extractor {
    model_that(move |body| {
        if body.contains("You consolidate numbered notes") {
            claims(body)
        } else if body.contains("work-outcome signals") {
            (200, lessons.clone())
        } else {
            (
                200,
                json!({"events": [], "relations": [], "lessons": [], "outcomes": []}),
            )
        }
    })
}

/// A model on a loopback port that answers every request by its body.
pub(crate) fn model_that(
    mut answers: impl FnMut(&str) -> (u16, Value) + Send + 'static,
) -> Extractor {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = Vec::new();
            let mut part = [0_u8; 4096];
            let body = loop {
                let n = stream.read(&mut part).unwrap_or(0);
                request.extend_from_slice(&part[..n]);
                let text = String::from_utf8_lossy(&request).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    if n == 0 {
                        break String::new();
                    }
                    continue;
                };
                let head = head.to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                    .unwrap_or(0);
                if body.len() >= length || n == 0 {
                    break body.to_string();
                }
            };
            let (status, content) = answers(&body);
            let answer = if status == 200 && content.get("choices").is_none() {
                let text = content
                    .as_str()
                    .map_or_else(|| content.to_string(), str::to_string);
                json!({"model": "m", "choices": [{"message": {"content": text}}]}).to_string()
            } else {
                content.to_string()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    Extractor::Compat(Box::new(super::super::super::extractor::Compat::new(
        &base, "m", None, 512, 10.0, None,
    )))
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

fn says(entity: &str, value: &str, note: usize) -> Value {
    json!({"entity": entity, "attribute": "state", "value": value, "source": note})
}

struct Fixture {
    svc: Arc<Service>,
    ready: Arc<Ready>,
    extractor: Extractor,
}

impl Fixture {
    async fn new(claims: Value, lessons: Value) -> Fixture {
        let (svc, ready) = fixture_service().await;
        Fixture {
            svc,
            ready,
            extractor: model(claims, lessons),
        }
    }

    async fn note(&self, text: &str) -> i64 {
        store_note(&self.svc, &self.ready, &caller(), text).await
    }

    async fn dream(&self) -> Map<String, Value> {
        self.svc.ensure_init().await.unwrap();
        let flights = &self.ready.dream_run.flight;
        let flight = flights.begin(Trigger::Mcp, now()).unwrap();
        let (svc, ready, x) = (&self.svc, &self.ready, &self.extractor);
        let config = svc.runtime_config();
        dream_run(svc, &config, ready, &caller(), "fixture", x, None, flight)
            .await
            .unwrap()
    }

    /// The rows of one text query, each its columns joined with `|`.
    async fn rows(&self, sql: &str) -> Vec<String> {
        crate::txn::with_client(self.ready.storage.client(), |c| c.query(sql, &[]))
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    }

    /// The facts in the bank as `entity|value`, sorted.
    async fn facts(&self) -> Vec<String> {
        self.rows(
            "SELECT entity || '|' || value FROM facts WHERE status = 'current' \
             ORDER BY entity COLLATE \"C\"",
        )
        .await
    }

    async fn set(&self, entity: &str, value: &str) {
        let a = CortexWriteArgs::new(entity, "state", value);
        crate::fact_set::cortex_write(&self.svc, &self.ready, &caller(), "other".into(), a)
            .await
            .unwrap();
    }

    /// The next fact is saved.
    async fn next_fact_is_saved(&self) {
        self.set("next fact", "fine").await;
        assert!(self.ready.cortex.snapshot().dirty_slots.is_empty());
    }
}

/// The pass was committed, and the next one finds no note.
async fn done(f: &Fixture, out: &Map<String, Value>) {
    assert!(!out.contains_key("hold_phase"), "{out:?}");
    let next = f.dream().await;
    assert_eq!(next["pulled"], json!(0), "{next:?}");
    assert!(!next.contains_key("claims_not_stored"), "{next:?}");
}

/// Every kind of text that cannot be stored, among claims that can: those
/// are saved, and each of the others is counted with its note and field.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn claims_that_cannot_be_stored_are_counted_with_their_field() {
    let long = random_text();
    let mut hedged = says("Refused", "text", 1);
    hedged["stance"] = json!("per\0haps");
    let mut loose = says("Refused", "text\0", 1);
    loose.as_object_mut().unwrap().remove("source");
    let claims = json!({"claims": [
        says("Alpha Server", "north", 1),
        says("Refused", "text\0", 1),
        says("Ref\0used", "text", 1),
        {"entity": "Alpha Server", "attribute": "checklist", "value": long, "op": "add",
         "source": 1},
        {"entity": "Refused", "attribute": "st\0ate", "value": "text", "source": 1},
        says(&long, "text", 1),
        hedged,
        loose,
        says("Garden Bed", "planted", 2),
    ]});
    let f = Fixture::new(claims, json!({"lessons": []})).await;
    let (alpha, _) = (f.note(ALPHA).await, f.note(BETA).await);
    let out = f.dream().await;
    assert_eq!(out["claims_not_stored"], json!(7), "{out:?}");
    let named = |field: &str| json!({"entry_id": alpha, "field": field});
    assert_eq!(
        out["not_stored"],
        json!([
            named("value"),
            named("entity"),
            named("member"),
            named("attribute"),
            named("entity and attribute"),
            named("stance"),
            {"entry_id": null, "field": "value"},
        ])
    );
    assert_eq!(
        f.facts().await,
        ["Alpha Server|north", "Garden Bed|planted"]
    );
    done(&f, &out).await;
    f.next_fact_is_saved().await;
}

/// A removal stores nothing but the trace of its note, which holds the names:
/// they are checked all the same.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_removal_under_names_that_cannot_be_stored_is_counted_too() {
    let mut gone = says(&random_text(), "chisel", 1);
    gone["op"] = json!("remove");
    let claims = json!({"claims": [gone, says("Garden Bed", "planted", 2)]});
    let f = Fixture::new(claims, json!({"lessons": []})).await;
    let alpha = f.note(ALPHA).await;
    f.note(BETA).await;
    let out = f.dream().await;
    let want = json!([{"entry_id": alpha, "field": "entity and attribute"}]);
    assert_eq!(out["not_stored"], want, "{out:?}");
    assert_eq!(f.facts().await, ["Garden Bed|planted"]);
    done(&f, &out).await;
}

/// The same for a dated event. A date PostgreSQL cannot read counts as none.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_event_that_cannot_be_stored_is_counted_too() {
    let event = |description: &str, actor: &str, date: &str| json!({"description": description, "actor": actor, "date": date, "source": 1});
    let claims = json!({
        "claims": [says("Alpha Server", "north", 1)],
        "events": [
            event("Moved\0 north", "team", "2026-01-12"),
            event("Moved north", "te\0am", "2026-01-12"),
            event("Moved north", &random_text(), "2026-01-12"),
            event("Moved north", "team", "2026-01-12"),
            event("Moved behind the balancer", "team", "2026-01-1\u{662}"),
        ],
    });
    let f = Fixture::new(claims, json!({"lessons": []})).await;
    let alpha = f.note(ALPHA).await;
    let out = f.dream().await;
    let named = |field: &str| json!({"entry_id": alpha, "field": field});
    let want = json!([named("event"), named("actor"), named("actor")]);
    assert_eq!(out["not_stored"], want, "{out:?}");
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
    let events = "SELECT description || '|' || COALESCE((occurred_at AT TIME ZONE 'UTC')::date::text, \
                  'none') FROM chronicle_events ORDER BY description COLLATE \"C\"";
    assert_eq!(
        f.rows(events).await,
        ["Moved behind the balancer|none", "Moved north|2026-01-12"]
    );
    done(&f, &out).await;
}

/// A shorter wording of the current value confirms it and stores no text of
/// its own, but its journal row holds the text: it is checked all the same.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_restating_claim_is_checked_like_any_other() {
    let claims = json!({"claims": [says("Alpha Server", "north\0 region behind", 1),
                                   says("Garden Bed", "planted", 2)]});
    let f = Fixture::new(claims, json!({"lessons": []})).await;
    f.set("Alpha Server", "north region behind the balancer")
        .await;
    let alpha = f.note(ALPHA).await;
    f.note(BETA).await;
    let out = f.dream().await;
    let want = json!([{"entry_id": alpha, "field": "value"}]);
    assert_eq!(out["not_stored"], want, "{out:?}");
    assert_eq!(
        f.facts().await,
        [
            "Alpha Server|north region behind the balancer",
            "Garden Bed|planted",
        ]
    );
    done(&f, &out).await;
}

/// A lesson that cannot be stored is its own error, not the batch's.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_lesson_that_cannot_be_stored_leaves_the_others() {
    let lesson = |task: &str, aspect: &str, text: &str, about: &str, confidence: f64| {
        json!({"task": task, "aspect": aspect, "lesson": text, "about": about, "polarity": "+",
               "outcome": "success", "confidence": confidence})
    };
    let long = random_text();
    let lessons = json!({"lessons": [
        lesson("ship hotfix", "approach", "Patch first.", "hotfix", 0.8),
        lesson("ship hotfix", "pitfall", "Patch\0 later.", "hotfix", 0.8),
        lesson("ship hotfix", "tool", "Use the script.", "scr\0ipt", 0.8),
        lesson("ship hotfix", &long, "Too long.", "hotfix", 0.8),
        lesson("roll back", "approach", "Keep the tag.", "tags", 1e-50),
    ]});
    let f = Fixture::new(json!({"claims": []}), lessons).await;
    let signal = "INSERT INTO outcome_signals (task, outcome, detail, polarity, origin, \
                  created_at) VALUES ('ship hotfix', 'success', 'patched first', '+', 'agent', \
                  extract(epoch FROM now()))";
    crate::txn::with_client(f.ready.storage.client(), |c| c.batch_execute(signal))
        .await
        .unwrap();
    let out = f.dream().await;
    assert_eq!(out["lessons"]["lessons"], json!(2), "{out:?}");
    assert_eq!(out["lessons"]["write_errors"], json!(3), "{out:?}");
    let stored = "SELECT entity || '|' || value FROM lessons ORDER BY entity COLLATE \"C\"";
    assert_eq!(
        f.rows(stored).await,
        ["roll back|Keep the tag.", "ship hotfix|Patch first."]
    );
    let waiting = "SELECT count(*)::text FROM outcome_signals WHERE consumed_at IS NULL";
    assert_eq!(f.rows(waiting).await, ["0"]);
    assert!(f.ready.lessons.snapshot().dirty_slots.is_empty());
}

/// The answer to a refused promotion: no fact was promoted, and the next save
/// is clean.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_refused_promotion_is_answered_as_no_promotion() {
    let f = Fixture::new(json!({"claims": []}), json!({"lessons": []})).await;
    let mut cfg = f.svc.config.memory.clone();
    cfg.cortex_auto_promote = true;
    let store = async |text: &str, source: &str| {
        let mut args = Map::new();
        args.insert("text".into(), json!(text));
        args.insert("source".into(), json!(source));
        crate::store::memory_store(&f.svc, &f.ready, &cfg, &caller(), "fixture", &args)
            .await
            .unwrap()
    };
    // The note is stored; the entity its fact would have is too long.
    let long = format!("{} server is neovim", random_text());
    let out = store(&long, "tool").await;
    assert_eq!(out["stored"], json!(true), "{out}");
    assert_eq!(out["cortex_promoted"], json!(0), "{out}");
    let next = store("my editor is neovim", "tool").await;
    assert_eq!(next["cortex_promoted"], json!(1), "{next}");
    f.next_fact_is_saved().await;
    assert_eq!(f.facts().await.len(), 2);
}
