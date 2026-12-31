//! PostgreSQL commits a change and its answer is lost. Whatever the change
//! writes, the bank then holds all of it, in memory as in PostgreSQL, and
//! the same call made again adds nothing. These are the calls that write in
//! most places: `random_bank_tests.rs` loses the answers of others, makes no
//! consolidation or reinstatement, forgets no note a lesson rests on and
//! brings back no world fact that was retired as a duplicate.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::gate_tests::{Fixture, Who, call, count, execute, open, try_call_as};
use crate::graph_review_tools::slots::{Staged, Store, fingerprint};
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
async fn a_correction_whose_answer_is_lost_is_whole() {
    let f = holding("lost-supersede", &[OLD]).await;
    let args = json!({"old_text": OLD, "new_text": NEW});
    let ready = unanswered(&f, "memory_supersede", &args).await;
    for repeated in [false, true] {
        if repeated {
            let _ = again(&f, "memory_supersede", &args).await;
        }
        let want = [replaced(OLD), live(NEW)];
        assert_eq!(notes(&ready).await, want, "repeated: {repeated}");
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

/// The current world facts by attribute, the same in both copies, and how
/// many restores the bank records.
async fn world(ready: &Ready) -> (Vec<String>, i64) {
    let sql = "SELECT attribute_norm FROM world_facts WHERE status = 'current' ORDER BY 1";
    let stored = ready.storage.client().query(sql, &[]).await.unwrap();
    let stored: Vec<String> = stored.iter().map(|r| r.get(0)).collect();
    let current = Staged::of(ready, Store::World).current_index();
    let mut resident: Vec<String> = current.into_keys().map(|slot| slot.1).collect();
    resident.sort();
    assert_eq!(resident, stored, "memory and PostgreSQL hold the same");
    let restores = "SELECT count(*) FROM store_decisions WHERE action = 'restore'";
    (stored, count(ready, restores).await)
}

/// A host with one world fact under two names, the longer one forgotten: both
/// records before that, and the forgotten one after it.
async fn one_forgotten(label: &str) -> (Fixture, [Map<String, Value>; 3]) {
    let f = open(label, "").await;
    for (attribute, value) in [
        ("OS", "Debian 12"),
        ("Operating System", "Debian 12 (bookworm)"),
    ] {
        let args = json!({"entity": "Host", "attribute": attribute, "value": value});
        call(&f.app, "memory_world_set", args).await;
    }
    let before = Staged::of(&f.ready, Store::World);
    let index = before.current_index();
    let [kept, dropped] =
        ["os", "operating-system"].map(|a| index[&("host".to_string(), a.to_string())]);
    let args = json!({"scope": "world", "entity": "Host", "attribute": "Operating System"});
    call(&f.app, "memory_forget", args).await;
    assert_eq!(world(&f.ready).await, (vec!["os".to_string()], 0));
    let retired = Staged::of(&f.ready, Store::World).snapshot(dropped);
    let [kept, dropped] = [kept, dropped].map(|i| before.snapshot(i).unwrap());
    (f, [kept, dropped, retired.unwrap()])
}

fn both() -> Vec<String> {
    vec!["operating-system".into(), "os".into()]
}

const RESTORE: &str = "memory_graph_review";

fn restore() -> Value {
    json!({"action": "restore_slot", "store": "world", "src": "host|operating system"})
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_world_restore_whose_answer_is_lost_is_whole() {
    let (f, _) = one_forgotten("lost-restore").await;
    let ready = unanswered(&f, RESTORE, &restore()).await;
    assert_eq!(world(&ready).await, (both(), 1));
    let out = again(&f, RESTORE, &restore()).await.unwrap();
    assert_eq!(out["reason"], "slot_live", "{out}");
    assert_eq!(world(&ready).await, (both(), 1));
}

/// A fact the dream retired as a duplicate comes back in one transaction,
/// which reads the bank itself when its answer is lost.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_restored_duplicate_whose_answer_is_lost_is_whole() {
    let (f, [kept, dropped, retired]) = one_forgotten("lost-curated-restore").await;
    // The evidence that the dream writes beside the retired record.
    let evidence = json!({
        "_curation_retired_fingerprint": fingerprint(&retired),
        "_curation_duplicate": {
            "version": 1, "keep": "a", "a": kept, "b": dropped,
            "a_fingerprint": fingerprint(&kept), "b_fingerprint": fingerprint(&dropped),
            "loser_embedding": null,
        },
    });
    let sql = "UPDATE store_decisions SET record = record || $1 WHERE action = 'retire'";
    let client = f.ready.storage.client();
    assert_eq!(client.execute(sql, &[&evidence]).await.unwrap(), 1);
    // PostgreSQL refuses the restore's record: nothing of it remains.
    execute(
        &f.ready,
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused'; END $$; \
         CREATE TRIGGER refuse BEFORE INSERT ON store_decisions \
         FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .await;
    let told = again(&f, RESTORE, &restore()).await.unwrap_err();
    assert!(told.to_string().contains("rolled back"), "{told}");
    assert_eq!(world(&f.ready).await, (vec!["os".to_string()], 0));
    execute(&f.ready, "DROP TRIGGER refuse ON store_decisions").await;

    crate::txn::lost_answer::arm(1);
    let out = again(&f, RESTORE, &restore()).await.unwrap();
    assert_eq!(out["source"], "reconciled", "{out}");
    assert_eq!(world(&f.ready).await, (both(), 1));
    let ready = f.svc.ensure_init().await.unwrap();
    assert_eq!(world(&ready).await, (both(), 1));
    let out = again(&f, RESTORE, &restore()).await.unwrap();
    assert_eq!(out["restored"], 0, "{out}");
    assert_eq!(world(&ready).await, (both(), 1));
}
