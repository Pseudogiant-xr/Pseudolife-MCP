//! `memory_fact_set`'s answer to a long write (#2392), through the real
//! tool body and binder on a disposable bank: a long value over a long
//! value answers its kind, slot and lengths in a bounded answer,
//! `memory_history` still serves the old value whole, and a contested
//! answer keeps both competing values whole.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) with the offline embedder.

use serde_json::json;

use crate::read::fact_get::alias_tests::{call, fixture_app};

/// Under the two 3,500-byte values this answer echoed in full before #2392
/// (over 7,000 bytes), with room for the record's other fields and two
/// 200-byte prefixes. Measured at 983 bytes on the Linux dev box (this test,
/// 13 December 2026).
const ANSWER_BOUND: usize = 2_000;

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_long_rewrite_answers_its_kind_and_lengths_through_the_tool() {
    let app = fixture_app().await;
    let (first, second) = (
        format!("first handoff {}", "a".repeat(3_486)),
        format!("second handoff {}", "b".repeat(3_485)),
    );
    let slot = json!({"entity": "echo-fixture", "attribute": "handoff"});
    let write = |value: &str| {
        let mut args = slot.clone();
        args["value"] = json!(value);
        args
    };

    let inserted = call(&app, "memory_fact_set", write(&first)).await;
    assert_eq!(inserted["action"], "inserted", "{inserted}");
    assert_eq!(inserted["value_bytes"], 3_500, "{inserted}");

    let answer = call(&app, "memory_fact_set", write(&second)).await;
    let text = answer.to_string();
    eprintln!("superseding answer: {} bytes", text.len());
    assert!(text.len() < ANSWER_BOUND, "{} bytes: {text}", text.len());
    assert_eq!(answer["action"], "superseded", "{answer}");
    assert_eq!(answer["entity"], "echo-fixture");
    assert_eq!(answer["attribute"], "handoff");
    assert_eq!(answer["value_bytes"], 3_500);
    assert_eq!(answer["supersedes_value_bytes"], 3_500);
    assert!(
        answer["value"]
            .as_str()
            .unwrap()
            .starts_with("second handoff "),
        "{answer}"
    );
    assert!(
        answer["supersedes_value"]
            .as_str()
            .unwrap()
            .starts_with("first handoff "),
        "{answer}"
    );

    // The way back to the whole previous value, as the description names it.
    let history = call(&app, "memory_history", slot.clone()).await;
    let versions: Vec<&str> = history["versions"]
        .as_array()
        .unwrap_or_else(|| panic!("{history}"))
        .iter()
        .filter_map(|v| v["value"].as_str())
        .collect();
    assert!(versions.contains(&first.as_str()), "{history}");

    // A contested answer: both values whole, though they share 3,000 bytes.
    let shared = "h".repeat(3_000);
    let (theirs, mine) = (format!("{shared} user"), format!("{shared} agent"));
    let contested = json!({"entity": "echo-fixture", "attribute": "contested"});
    let mut user = contested.clone();
    user["value"] = json!(theirs);
    user["origin"] = json!("user");
    call(&app, "memory_fact_set", user).await;
    let mut agent = contested.clone();
    agent["value"] = json!(mine);
    agent["origin"] = json!("agent");
    let parked = call(&app, "memory_fact_set", agent).await;
    assert_eq!(parked["action"], "contested", "{parked}");
    assert_eq!(parked["value"], json!(mine));
    assert_eq!(parked["current"]["value"], json!(theirs));
    assert!(parked.get("value_bytes").is_none(), "{parked}");
}
