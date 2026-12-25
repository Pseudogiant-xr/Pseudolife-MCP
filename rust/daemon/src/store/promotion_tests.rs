//! Automatic promotion from `memory_store` to the cortex, through the tools
//! on a disposable bank with the offline embedder: which slots a store
//! promotes, at what confidence and origin, when it promotes nothing, and
//! that what it promoted is what PostgreSQL holds. Every expected value is
//! what the w2e scenarios `cortex-auto-promote`, `-set`, `-confidence`,
//! `-disabled` and `-eligibility` (`rust/daemon/harness/w2e_auto_promote.py`)
//! recorded from the Python daemon.
//!
//! A restart is a fresh service booted over the same bank in this process
//! (`Fixture::reopen`), after the first is drained and dropped without a
//! save, so only what the store path saved survives.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each.

use serde_json::{Value, json};

use super::gate_tests::{Fixture, Who, call, call_from, count, open, place, query_row, try_call};

const ENABLED: &str = "memory:\n  cortex:\n    auto_promote: true\n  dream:\n    enabled: false\n";
const SENTENCE: &str = "I have a Ragdoll cat named Jacque";

async fn get(f: &Fixture, entity: &str, attribute: &str) -> Value {
    call(
        &f.app,
        "memory_fact_get",
        json!({"entity": entity, "attribute": attribute}),
    )
    .await
}

async fn store(f: &Fixture, args: Value) -> Value {
    call(&f.app, "memory_store", args).await
}

/// The served value, confidence and origin of a slot's current record.
fn served(out: &Value) -> (Value, Value, Value) {
    let r = &out["record"];
    (
        r["value"].clone(),
        r["confidence"].clone(),
        r["origin"].clone(),
    )
}

fn contenders(out: &Value) -> Vec<(Value, Value)> {
    out["contenders"]
        .as_array()
        .unwrap_or_else(|| panic!("no contenders list: {out}"))
        .iter()
        .map(|c| (c["value"].clone(), c["status"].clone()))
        .collect()
}

/// Every resident record at a slot: (value, status, writer, session).
fn records(
    f: &Fixture,
    entity: &str,
    attribute: &str,
) -> Vec<(String, String, Option<String>, Option<String>)> {
    let key = crate::stores::cortex::slot_key(entity, attribute);
    let mut out: Vec<_> = f
        .ready
        .cortex
        .snapshot()
        .records
        .iter()
        .filter(|r| r.key() == &key)
        .map(|r| {
            (
                r.value.clone(),
                r.status.clone(),
                r.writer_id.clone(),
                r.session_id.clone(),
            )
        })
        .collect();
    out.sort();
    out
}

/// `cortex-auto-promote`: a store promotes each slot of its text, at the
/// configured confidence, with the origin its source implies unless an
/// explicit origin names another; a repeat confirms; a lower tier contends;
/// a refused call promotes nothing; and all of it is what PostgreSQL holds.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_store_promotes_its_slots_and_postgresql_keeps_them() {
    let f = open("cortex-auto-promote", ENABLED).await;
    assert!(f.svc.config.memory.cortex_auto_promote && f.svc.config.memory.cortex.enabled);
    assert_eq!(f.svc.config.memory.cortex_promote_confidence, 0.5);

    let promotion = Who {
        writer: Some("promotion-writer"),
        session: Some("promotion"),
    };
    let out = call_from(
        &f.app,
        "memory_store",
        json!({"text": SENTENCE, "source": "conversation"}),
        promotion,
    )
    .await;
    assert_eq!(
        (&out["stored"], &out["cortex_promoted"]),
        (&json!(true), &json!(2)),
        "{out}"
    );
    assert_eq!(
        served(&get(&f, "Jacque", "type").await),
        (json!("cat"), json!(0.5), json!("user"))
    );
    assert_eq!(
        served(&get(&f, "Jacque", "breed").await),
        (json!("Ragdoll"), json!(0.5), json!("user"))
    );
    // The promoted record carries the store's writer and session.
    assert_eq!(
        records(&f, "Jacque", "type"),
        [(
            "cat".to_string(),
            "current".to_string(),
            Some("promotion-writer".to_string()),
            Some("promotion".to_string())
        )]
    );

    // An admitted restatement confirms both facts.
    let out = call_from(
        &f.app,
        "memory_store",
        json!({"text": SENTENCE, "source": "conversation"}),
        Who {
            writer: None,
            session: Some("promotion"),
        },
    )
    .await;
    assert_eq!(out["cortex_promoted"], 2, "{out}");
    assert_eq!(
        served(&get(&f, "Jacque", "type").await),
        (json!("cat"), json!(0.67), json!("user"))
    );

    // A tool's slot is an action; an assistant's lower tier contends with it.
    let out = store(&f, json!({"text": "my editor is neovim", "source": "tool"})).await;
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    assert_eq!(
        served(&get(&f, "user", "editor").await),
        (json!("neovim"), json!(0.5), json!("action"))
    );
    let out = store(
        &f,
        json!({"text": "my editor is emacs", "source": "assistant"}),
    )
    .await;
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    let editor = get(&f, "user", "editor").await;
    assert_eq!(
        served(&editor),
        (json!("neovim"), json!(0.5), json!("action")),
        "{editor}"
    );
    assert_eq!(
        contenders(&editor),
        [(json!("emacs"), json!("contested"))],
        "{editor}"
    );
    // Explicit origin wins over the source's lower tier.
    let out = store(
        &f,
        json!({"text": "my editor is vim", "source": "assistant", "origin": "user"}),
    )
    .await;
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    let editor = get(&f, "user", "editor").await;
    assert_eq!(
        served(&editor),
        (json!("vim"), json!(0.5), json!("user")),
        "{editor}"
    );
    assert_eq!(
        contenders(&editor),
        [(json!("emacs"), json!("contested"))],
        "{editor}"
    );

    // A source with no tier promotes with no origin.
    let out = store(
        &f,
        json!({"text": "The relay port is 4001", "source": "notes"}),
    )
    .await;
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    assert_eq!(
        served(&get(&f, "relay", "port").await),
        (json!("4001"), json!(0.5), json!(""))
    );

    // An invalid explicit origin is refused before anything is stored or
    // promoted.
    let entries = count(&f.ready, "SELECT count(*) FROM entries").await;
    let refused = try_call(
        &f.app,
        "memory_store",
        json!({"text": "The gateway port is 4002", "source": "conversation", "origin": ""}),
        Who::default(),
    )
    .await
    .expect_err("an empty origin was accepted");
    assert_eq!(
        refused,
        json!({"error": "invalid_argument",
               "message": "origin: Input should be 'user', 'action' or 'agent'",
               "param": "origin"})
    );
    assert_eq!(get(&f, "gateway", "port").await["record"], Value::Null);
    assert_eq!(
        count(&f.ready, "SELECT count(*) FROM entries").await,
        entries
    );

    // The store's labels ride on the promoted record, and a later plain
    // user statement supersedes it under them.
    let out = store(
        &f,
        json!({"text": "my database is postgres", "source": "user",
               "authority": "quoted", "distortion_tolerance": "constraint"}),
    )
    .await;
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    let out = store(
        &f,
        json!({"text": "my database is sqlite", "source": "user"}),
    )
    .await;
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    let database = get(&f, "user", "database").await;
    assert_eq!(
        served(&database),
        (json!("sqlite"), json!(0.5), json!("user")),
        "{database}"
    );
    assert_eq!(
        (
            &database["record"]["authority"],
            &database["record"]["distortion_tolerance"]
        ),
        (&json!("quoted"), &json!("constraint")),
        "{database}"
    );

    // Empty text and a text with no slot promote nothing.
    let out = store(&f, json!({"text": "   "})).await;
    assert_eq!(
        (&out["reason"], &out["cortex_promoted"]),
        (&json!("empty"), &json!(0)),
        "{out}"
    );
    let out = store(
        &f,
        json!({"text": "I should remember to use memory tools to store facts."}),
    )
    .await;
    assert_eq!(
        (&out["stored"], &out["cortex_promoted"]),
        (&json!(true), &json!(0)),
        "{out}"
    );

    // A restart (a fresh service over the bank) reads back: the confirmed facts, their writer (the
    // header-less confirm's `unknown`) and session, and the contender.
    let f = f.reopen().await;
    assert_eq!(
        records(&f, "Jacque", "type"),
        [(
            "cat".to_string(),
            "current".to_string(),
            Some("unknown".to_string()),
            Some("promotion".to_string())
        )]
    );
    assert_eq!(
        served(&get(&f, "Jacque", "type").await),
        (json!("cat"), json!(0.67), json!("user"))
    );
    let editor = get(&f, "user", "editor").await;
    assert_eq!(
        served(&editor),
        (json!("vim"), json!(0.5), json!("user")),
        "{editor}"
    );
    assert_eq!(
        contenders(&editor),
        [(json!("emacs"), json!("contested"))],
        "{editor}"
    );
    let database = get(&f, "user", "database").await;
    assert_eq!(
        served(&database),
        (json!("sqlite"), json!(0.5), json!("user")),
        "{database}"
    );
    assert_eq!(
        (
            &database["record"]["authority"],
            &database["record"]["distortion_tolerance"]
        ),
        (&json!("quoted"), &json!("constraint")),
        "{database}"
    );
}

/// `cortex-auto-promote-set`: a slot that holds a set is never overwritten
/// by a promoted scalar.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_promoted_scalar_never_overwrites_a_set() {
    let f = open("cortex-auto-promote-set", ENABLED).await;
    let seeded = call(
        &f.app,
        "memory_set_add",
        json!({"entity": "user", "attribute": "database", "member": "postgres"}),
    )
    .await;
    assert!(seeded.get("error").is_none(), "fixture: {seeded}");
    let out = store(
        &f,
        json!({"text": "my database is mysql", "source": "conversation"}),
    )
    .await;
    assert_eq!(
        (&out["stored"], &out["cortex_promoted"]),
        (&json!(true), &json!(0)),
        "{out}"
    );
    let database = get(&f, "user", "database").await;
    let record = &database["record"];
    assert_eq!(record["kind"], "set", "{database}");
    let members: Vec<&Value> = record["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["value"])
        .collect();
    assert_eq!(members, [&json!("postgres")], "{database}");
    assert_eq!(record["removed"], json!([]), "{database}");
}

/// `cortex-auto-promote-confidence`: `promote_confidence` is the confidence
/// a promoted fact is written at (0.4 here, the default 0.5 in
/// `a_store_promotes_its_slots_and_postgresql_keeps_them`). The scenario's
/// write-dedup outcome is not pinned here: see the pull request.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn promote_confidence_is_the_promoted_confidence() {
    let f = open(
        "cortex-auto-promote-confidence",
        "memory:\n  cortex:\n    auto_promote: true\n    promote_confidence: 0.4\n  dream:\n    enabled: false\n    write_dedup_min_jaccard: 0.4\n",
    )
    .await;
    assert_eq!(f.svc.config.memory.cortex_promote_confidence, 0.4);
    assert_eq!(f.svc.runtime_config().dream.write_dedup_min_jaccard, 0.4);
    let seeded = call(
        &f.app,
        "memory_fact_set",
        json!({"entity": "relay bridge", "attribute": "host", "value": "local"}),
    )
    .await;
    assert!(seeded.get("error").is_none(), "fixture: {seeded}");
    let out = store(
        &f,
        json!({"text": "The relay port is 4001", "source": "action"}),
    )
    .await;
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    assert_eq!(
        served(&get(&f, "relay", "port").await),
        (json!("4001"), json!(0.4), json!("action"))
    );
}

/// `cortex-auto-promote-disabled`, first half: with `auto_promote` off a
/// store promotes nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn nothing_is_promoted_with_auto_promote_off() {
    let f = open(
        "cortex-auto-promote-disabled",
        &ENABLED.replace("auto_promote: true", "auto_promote: false"),
    )
    .await;
    assert!(!f.svc.config.memory.cortex_auto_promote && f.svc.config.memory.cortex.enabled);
    let out = store(&f, json!({"text": SENTENCE})).await;
    assert_eq!(
        (&out["stored"], &out["cortex_promoted"]),
        (&json!(true), &json!(0)),
        "{out}"
    );
    assert_eq!(records(&f, "Jacque", "type"), []);
    assert_eq!(get(&f, "Jacque", "type").await["record"], Value::Null);
}

/// `cortex-auto-promote-disabled`, second half: with the cortex off,
/// `auto_promote` on promotes nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn nothing_is_promoted_with_the_cortex_off() {
    let f = open(
        "cortex-auto-promote-disabled-cortex",
        &ENABLED.replace(
            "auto_promote: true",
            "auto_promote: true\n    enabled: false",
        ),
    )
    .await;
    assert!(f.svc.config.memory.cortex_auto_promote && !f.svc.config.memory.cortex.enabled);
    let out = store(&f, json!({"text": "I have a Siamese cat named Maple"})).await;
    assert_eq!(
        (&out["stored"], &out["cortex_promoted"]),
        (&json!(true), &json!(0)),
        "{out}"
    );
    assert_eq!(records(&f, "Maple", "type"), []);
}

/// `cortex-auto-promote-eligibility`: surprise threshold 0.99 with the meta
/// filter on. A restatement the surprise gate refuses still promotes (it
/// confirms the facts it repeats); a store the meta filter refuses promotes
/// nothing, slot or not, and the meta filter decides before the gate, which
/// would otherwise have refused it as a near duplicate and promoted it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_gate_refusal_still_promotes_and_a_meta_refusal_never_does() {
    let f = open(
        "cortex-auto-promote-eligibility",
        &ENABLED.replace(
            "memory:\n",
            "memory:\n  surprise_threshold: 0.99\n  meta_filter:\n    enabled: true\n",
        ),
    )
    .await;
    assert_eq!(f.svc.config.memory.surprise_threshold, 0.99);
    assert!(f.svc.config.memory.meta_filter_enabled && f.svc.config.memory.cortex_auto_promote);

    let out = store(&f, json!({"text": SENTENCE, "source": "conversation"})).await;
    assert_eq!(
        (&out["stored"], &out["cortex_promoted"]),
        (&json!(true), &json!(2)),
        "{out}"
    );

    let near = format!("{SENTENCE}.");
    let q = query_row(&f.ready, &near);
    place(&f.ready, &q, Some((SENTENCE, 1.0 - 0.0445)));
    let out = store(&f, json!({"text": near, "source": "conversation"})).await;
    assert_eq!(out["stored"], false, "{out}");
    assert_eq!(out["reason"], "below_surprise_threshold", "{out}");
    assert_eq!(out["surprise"], json!(0.0445), "{out}");
    assert_eq!(out["cortex_promoted"], 2, "{out}");
    assert_eq!(
        served(&get(&f, "Jacque", "breed").await),
        (json!("Ragdoll"), json!(0.67), json!("user"))
    );

    // The recording names no similarity for this text (the meta filter
    // answered first); any above 0.01 is a refusal at 0.99, so the held
    // entry is placed at 0.5 to make the gate's verdict a refusal.
    let meta = "I don't have stored information; my editor is notepad";
    let q = query_row(&f.ready, meta);
    place(&f.ready, &q, Some((SENTENCE, 0.5)));
    let out = store(&f, json!({"text": meta, "source": "assistant"})).await;
    assert_eq!(out["stored"], false, "{out}");
    assert_eq!(out["reason"], "filtered_meta", "{out}");
    assert_eq!(out["surprise"], json!(0.0), "{out}");
    assert_eq!(out["cortex_promoted"], 0, "{out}");
    assert_eq!(get(&f, "user", "editor").await["record"], Value::Null);
    assert_eq!(count(&f.ready, "SELECT count(*) FROM entries").await, 1);
}
