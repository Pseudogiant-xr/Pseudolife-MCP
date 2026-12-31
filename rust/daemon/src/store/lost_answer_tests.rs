//! PostgreSQL commits a change and its answer is lost. Whatever the change
//! writes, the bank then holds all of it, in memory as in PostgreSQL, and
//! the same call made again adds nothing. These are the calls that write in
//! most places: `random_bank_tests.rs` loses the answers of others, makes no
//! consolidation or reinstatement and forgets no note a lesson rests on.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each.

use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::gate_tests::{Fixture, Who, call, count, execute, open, try_call_as};
use crate::service::Ready;

const OLD: &str = "The staging cache keeps an entry for five minutes.";
const TWIN: &str = "Entries stay in the staging cache for 300 seconds.";
const NEW: &str = "The staging cache keeps an entry for one hour.";
const OTHER: &str = "The deploy checklist has nine steps.";

/// A bank that holds `texts`, each stored through the tool.
async fn holding(label: &str, texts: &[&str]) -> Fixture {
    let f = open(label, "").await;
    for text in texts {
        let out = call(&f.app, "memory_store", json!({"text": text})).await;
        assert_eq!(out["stored"], true, "{out}");
    }
    f
}

/// Each note with the text that replaced it, by text: the same in both copies.
async fn notes(ready: &Ready) -> Vec<(String, Option<String>)> {
    let stored = ready
        .storage
        .client()
        .query(
            "SELECT text, superseded_at IS NULL, superseded_by_text FROM entries",
            &[],
        )
        .await
        .unwrap();
    let mut stored: Vec<_> = (stored.iter())
        .map(|r| (r.get(0), r.get::<_, bool>(1), r.get(2)))
        .collect();
    let mut resident: Vec<_> = (ready.bank.read().unwrap().entries.iter())
        .map(|e| {
            let live = e.superseded_at.is_none();
            (e.text.clone(), live, e.superseded_by_text.clone())
        })
        .collect();
    stored.sort();
    resident.sort();
    assert_eq!(resident, stored, "memory and PostgreSQL hold the same");
    (stored.into_iter())
        .map(|(text, live, by): (String, bool, Option<String>)| {
            assert_eq!(live, by.is_none(), "{text}");
            (text, by)
        })
        .collect()
}

/// The call, its COMMIT answered by nothing, and what the next call reads.
async fn unanswered(f: &Fixture, tool: &str, args: &Value) -> Arc<Ready> {
    crate::txn::lost_answer::arm(1);
    let told = again(f, tool, args).await.expect_err("the answer was lost");
    assert!(crate::txn::commit_outcome_unknown(), "{told}");
    let ready = f.svc.ensure_init().await.unwrap();
    assert!(!crate::txn::commit_outcome_unknown());
    ready
}

/// The call as a reviewer, whom `memory_reinstate` asks for.
async fn again(f: &Fixture, tool: &str, args: &Value) -> Result<Value, Value> {
    Box::pin(try_call_as(
        "reviewer",
        &f.app,
        tool,
        args.clone(),
        Who::default(),
    ))
    .await
}

fn live(text: &str) -> (String, Option<String>) {
    (text.into(), None)
}

fn replaced(text: &str) -> (String, Option<String>) {
    (text.into(), Some(NEW.into()))
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_consolidation_whose_answer_is_lost_is_whole() {
    let f = holding("lost-consolidate", &[OLD, TWIN]).await;
    // What the replaced notes said happened, and the fact one supplied.
    execute(
        &f.ready,
        "INSERT INTO chronicle_events (recorded_at, occurred_at, actor, description, actor_norm, \
         description_norm, src_entry_id) SELECT 0, now(), 'a', text, 'a', text, id FROM entries; \
         INSERT INTO memory_traces SELECT 'staging-cache', 'lifetime', id, 0 FROM entries",
    )
    .await;
    let args = json!({"replaces": [OLD, TWIN], "new_text": NEW});
    let ready = unanswered(&f, "memory_consolidate", &args).await;
    for repeated in [false, true] {
        if repeated {
            let _ = again(&f, "memory_consolidate", &args).await;
        }
        let want = [replaced(TWIN), replaced(OLD), live(NEW)];
        assert_eq!(notes(&ready).await, want, "repeated: {repeated}");
        let events = "SELECT count(*) FROM chronicle_events WHERE invalidated_at IS NOT NULL";
        assert_eq!(count(&ready, events).await, 2);
        let traces = "SELECT count(*) FROM memory_trace_invalidations";
        assert_eq!(count(&ready, traces).await, 2);
    }
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_reinstatement_whose_answer_is_lost_is_whole() {
    let f = holding("lost-reinstate", &[OLD]).await;
    let args = json!({"old_text": OLD, "new_text": NEW});
    call(&f.app, "memory_supersede", args).await;
    assert_eq!(notes(&f.ready).await, [replaced(OLD), live(NEW)]);
    let (id, at) = {
        let bank = f.ready.bank.read().unwrap();
        let old = bank.entries.iter().find(|e| e.text == OLD).unwrap();
        assert_eq!(old.source, "agent");
        (old.id, old.superseded_at)
    };
    let sha = |s: &str| hex::encode(Sha256::digest(s.as_bytes()));
    let args = json!({
        "entry_id": id, "operation_id": "0f1e2d3c-4b5a-4968-8776-655443322110",
        "expected_text_sha256": sha(OLD), "expected_source_sha256": sha("agent"),
        "expected_superseded_at": at, "expected_superseded_by_text_sha256": sha(NEW),
        "evidence_packet_sha256": sha("evidence"), "reviewer_ids": ["reviewer"],
        "reason": "the replacement was wrong",
    });
    let ready = unanswered(&f, "memory_reinstate", &args).await;
    for repeated in [false, true] {
        if repeated {
            let out = again(&f, "memory_reinstate", &args).await.unwrap();
            assert_eq!(out["action"], "already_reinstated", "{out}");
        }
        assert_eq!(notes(&ready).await, [live(OLD), live(NEW)]);
        let decisions = "SELECT count(*) FROM entry_reinstatement_decisions";
        assert_eq!(count(&ready, decisions).await, 1);
    }
}

/// The forgotten note is the only source of a lesson, which goes with it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_whose_answer_is_lost_is_whole() {
    let f = holding("lost-forget", &[OLD, OTHER]).await;
    // The lesson as a dream leaves it, and an event the note told of.
    execute(
        &f.ready,
        "WITH note AS (SELECT id FROM entries WHERE text LIKE 'The staging%'), \
         lesson AS (INSERT INTO lessons (entity, attribute, entity_norm, attribute_norm, value, \
          status, confidence, origin, provenance, asserted_at, last_confirmed) \
          SELECT 'cache', 'method', 'cache', 'method', 'Wait it out.', 'current', 0.8, 'agent', \
          jsonb_build_array('entry:' || id), 1, 1 FROM note), \
         event AS (INSERT INTO chronicle_events (recorded_at, occurred_at, actor, description, \
          actor_norm, description_norm, src_entry_id) SELECT 0, now(), 'a', 'b', 'a', 'b', id \
          FROM note) \
         INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, decided_by, \
          reason, record, decided_at) SELECT 'lesson', 'cache', 'method', 'lineage', \
          'lesson_synthesis', 'verified_dependencies', jsonb_build_object('lesson', \
          'Wait it out.', 'asserted_at', 1.0, 'source_entry_ids', jsonb_build_array(id)), 1 \
          FROM note",
    )
    .await;
    let lessons = crate::stores::lessons::hydrate(f.ready.storage.client()).await;
    f.ready.lessons.write(|s| *s = lessons.unwrap());
    assert_eq!(f.ready.lessons.snapshot().current_records().count(), 1);
    let args = json!({"scope": "memory", "text": OLD});
    let ready = unanswered(&f, "memory_forget", &args).await;
    for repeated in [false, true] {
        if repeated {
            let out = again(&f, "memory_forget", &args).await.unwrap();
            assert_eq!(out["deleted_count"], 0, "{out}");
        }
        assert_eq!(notes(&ready).await, [live(OTHER)]);
        assert_eq!(ready.lessons.snapshot().current_records().count(), 0);
        for (rows, sql) in [
            (0, "SELECT count(*) FROM chronicle_events"),
            (0, "SELECT count(*) FROM lessons WHERE status = 'current'"),
            (1, "SELECT count(*) FROM lessons WHERE status = 'retired'"),
            (
                1,
                "SELECT count(*) FROM store_decisions WHERE decided_by = 'source_cascade'",
            ),
        ] {
            assert_eq!(count(&ready, sql).await, rows, "{sql}");
        }
    }
}
