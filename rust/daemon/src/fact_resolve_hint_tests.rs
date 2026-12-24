//! Following the resolve hints Pseudolife prints (#2270): the
//! `correct_with` hint on a contested slot names a call that works there,
//! and a `memory_fact_resolve` refusal an agent reaches by following a hint
//! names its cause and the next call.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) on a disposable bank
//! with the offline embedder, through the real tool bodies and binder.

use serde_json::{Value, json};

use crate::labels::py_repr;
use crate::read::fact_get::alias_tests::{alias, assistant_join, call, fixture_app};

/// Values whose embeddings sit apart. A member embeds as
/// `"{entity} {attribute} {member}"`, and the offline fixture embedder
/// places a text only by its share of even and odd vocabulary ids (unknown
/// words are odd; these four words are even). Against an all-unknown
/// member, `PARKED` sits at cosine 0.73 in the Atlas slot and 0.80 in the
/// nova-h slot; in the Lyra slot `bronze`, `SHORT` and `LONG` sit at 0.88,
/// 0.86 and 0.52 from each other.
const PARKED: &str = "memory cache document partition";
const SHORT: &str = "memory cache";
const LONG: &str = "memory cache document partition memory cache document partition memory cache";

fn slot(entity: &str, attribute: &str) -> String {
    format!(
        "entity={}, attribute={}",
        py_repr(entity),
        py_repr(attribute)
    )
}

/// The calls a hint for a contested set slot must offer: add the parked
/// value as a member, or discard it.
fn set_calls(entity: &str, attribute: &str, value: &str) -> [String; 2] {
    let s = slot(entity, attribute);
    [
        format!("memory_set_add({s}, member={})", py_repr(value)),
        format!("memory_fact_resolve({s}, accept=False)"),
    ]
}

async fn fact_get(app: &crate::http::App, entity: &str, attribute: &str) -> Value {
    call(
        app,
        "memory_fact_get",
        json!({"entity": entity, "attribute": attribute}),
    )
    .await
}

fn contender_values(got: &Value) -> Vec<String> {
    got["contenders"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c["value"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn member_values(got: &Value) -> Vec<String> {
    got["record"]["members"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|m| m["value"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The read's resolve hint offers the set calls for the contender's slot,
/// and never a `memory_fact_resolve` accept there.
fn check_set_hint(at: &str, got: &Value, calls: &[String; 2], fails: &mut Vec<String>) {
    let hint = got["record"]["correct_with"].as_str().unwrap_or_default();
    for want in calls {
        if !hint.contains(want.as_str()) {
            fails.push(format!("{at}: correct_with {hint:?} does not offer {want}"));
        }
    }
    if hint.contains("accept=<") || hint.contains("accept=True") {
        fails.push(format!(
            "{at}: correct_with {hint:?} offers an accept the set slot refuses"
        ));
    }
    if got.get("correction_note").is_none() {
        fails.push(format!("{at}: no correction_note"));
    }
}

/// An accept at the set slot is refused as before, and the refusal names
/// its cause and both calls that work.
async fn check_refusal(
    app: &crate::http::App,
    entity: &str,
    attribute: &str,
    calls: &[String; 2],
    fails: &mut Vec<String>,
) {
    let at = format!("resolve ({entity:?}, {attribute:?}) accept=true");
    let out = call(
        app,
        "memory_fact_resolve",
        json!({"entity": entity, "attribute": attribute, "accept": true}),
    )
    .await;
    if out["resolved"] != false || out["reason"] != "slot_holds_set" {
        fails.push(format!("{at}: want a slot_holds_set refusal, got {out}"));
        return;
    }
    let hint = out["hint"].as_str().unwrap_or_default();
    if !hint.contains("holds a set") {
        fails.push(format!("{at}: the refusal does not state its cause: {out}"));
    }
    for want in calls {
        if !hint.contains(want.as_str()) {
            fails.push(format!("{at}: the refusal does not offer {want}: {out}"));
        }
    }
}

/// Follow the hint's add: it answers `member_added`, and the slot then
/// reads settled, with no resolve hint and, when the read serves the set
/// itself, the parked value among `members`.
async fn follow_add(
    app: &crate::http::App,
    entity: &str,
    attribute: &str,
    value: &str,
    members: Option<&[&str]>,
    fails: &mut Vec<String>,
) -> Value {
    let at = format!("add {value:?} at ({entity:?}, {attribute:?})");
    let added = call(
        app,
        "memory_set_add",
        json!({"entity": entity, "attribute": attribute, "member": value}),
    )
    .await;
    if added["action"] != "member_added" {
        fails.push(format!("{at}: {added}"));
    }
    let got = fact_get(app, entity, attribute).await;
    let at = format!("{at}, then read it");
    if !contender_values(&got).is_empty() {
        fails.push(format!("{at}: still contested: {}", got["contenders"]));
    }
    let hint = got["record"]["correct_with"].as_str().unwrap_or_default();
    if hint.contains("memory_fact_resolve") {
        fails.push(format!("{at}: resolve hint on a settled slot: {hint}"));
    }
    if let Some(members) = members
        && member_values(&got) != members
    {
        fails.push(format!(
            "{at}: members {:?}, want {members:?}",
            member_values(&got)
        ));
    }
    added
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn following_a_resolve_hint_works_or_names_the_next_call() {
    let app = fixture_app().await;
    let mut fails = Vec::new();

    // 1-4. The issue's repro: a user-tier set member, a parked assistant
    //      join, the read's hint, then the accept it used to offer.
    let added = call(
        &app,
        "memory_set_add",
        json!({"entity": "Atlas Cluster", "attribute": "operators", "member": "alice"}),
    )
    .await;
    assert_eq!(added["action"], "member_added", "fixture: {added}");
    assistant_join(&app, "Atlas Cluster", "operators", PARKED).await;
    let calls = set_calls("Atlas Cluster", "operators", PARKED);
    let got = fact_get(&app, "Atlas Cluster", "operators").await;
    assert_eq!(contender_values(&got), [PARKED], "fixture: {got}");
    check_set_hint("read Atlas operators", &got, &calls, &mut fails);
    check_refusal(&app, "Atlas Cluster", "operators", &calls, &mut fails).await;
    follow_add(
        &app,
        "Atlas Cluster",
        "operators",
        PARKED,
        Some(&["alice", PARKED]),
        &mut fails,
    )
    .await;
    // The hint a second reader still holds: nothing is parked any more,
    // and the refusal says where to look.
    let again = call(
        &app,
        "memory_fact_resolve",
        json!({"entity": "Atlas Cluster", "attribute": "operators", "accept": true}),
    )
    .await;
    let read = format!("memory_fact_get({})", slot("Atlas Cluster", "operators"));
    if again["reason"] != "no_contender"
        || !again["hint"]
            .as_str()
            .is_some_and(|h| h.contains(read.as_str()))
    {
        fails.push(format!(
            "stale accept: want no_contender naming {read}, got {again}"
        ));
    }

    // The other half of the set hint: discarding the parked join.
    let added = call(
        &app,
        "memory_set_add",
        json!({"entity": "Atlas Cluster", "attribute": "reviewers", "member": "carol"}),
    )
    .await;
    assert_eq!(added["action"], "member_added", "fixture: {added}");
    assistant_join(&app, "Atlas Cluster", "reviewers", PARKED).await;
    let calls = set_calls("Atlas Cluster", "reviewers", PARKED);
    let got = fact_get(&app, "Atlas Cluster", "reviewers").await;
    check_set_hint("read Atlas reviewers", &got, &calls, &mut fails);
    let out = call(
        &app,
        "memory_fact_resolve",
        json!({"entity": "Atlas Cluster", "attribute": "reviewers", "accept": false}),
    )
    .await;
    if out["resolved"] != true {
        fails.push(format!("discard at a set slot: {out}"));
    }
    let got = fact_get(&app, "Atlas Cluster", "reviewers").await;
    if !contender_values(&got).is_empty() || member_values(&got) != ["carol"] {
        fails.push(format!("after the discard: {got}"));
    }

    // A scalar contender parked before its slot converted to a set (the
    // case the refusal was written for).
    let first = call(
        &app,
        "memory_fact_set",
        json!({"entity": "Lyra Store", "attribute": "tier", "value": "bronze", "origin": "user"}),
    )
    .await;
    assert_eq!(first["action"], "inserted", "fixture: {first}");
    let parked = call(
        &app,
        "memory_fact_set",
        json!({"entity": "Lyra Store", "attribute": "tier", "value": SHORT, "origin": "agent"}),
    )
    .await;
    assert_eq!(parked["action"], "contested", "fixture: {parked}");
    let converted = call(
        &app,
        "memory_set_add",
        json!({"entity": "Lyra Store", "attribute": "tier", "member": LONG}),
    )
    .await;
    assert_eq!(converted["action"], "member_added", "fixture: {converted}");
    // "bronze" shares no word with the added member: nothing is listed.
    if converted.get("contained_members").is_some() {
        fails.push(format!("Lyra add lists a member: {converted}"));
    }
    let calls = set_calls("Lyra Store", "tier", SHORT);
    let got = fact_get(&app, "Lyra Store", "tier").await;
    assert_eq!(got["record"]["kind"], "set", "fixture: {got}");
    check_set_hint("read Lyra tier", &got, &calls, &mut fails);
    check_refusal(&app, "Lyra Store", "tier", &calls, &mut fails).await;
    let added = follow_add(
        &app,
        "Lyra Store",
        "tier",
        SHORT,
        Some(&["bronze", LONG, SHORT]),
        &mut fails,
    )
    .await;
    // Through the real tool body: `LONG` holds every word of `SHORT`, so
    // the add lists it, and the add is still a new member (#2285).
    if added["contained_members"] != json!([LONG]) {
        fails.push(format!("Lyra add of SHORT does not list LONG: {added}"));
    }

    // The alias retry serves the canonical's settled scalar while the park
    // sits on a set slot under the typed name: the hint follows the
    // contender's slot, not the served record's kind.
    call(
        &app,
        "memory_fact_set",
        json!({"entity": "Nova Host", "attribute": "owner", "value": "infra", "origin": "user"}),
    )
    .await;
    alias(&app, "Nova Host", "nova-h").await;
    let added = call(
        &app,
        "memory_set_add",
        json!({"entity": "nova-h", "attribute": "owner", "member": "dana"}),
    )
    .await;
    assert_eq!(added["action"], "member_added", "fixture: {added}");
    assistant_join(&app, "nova-h", "owner", PARKED).await;
    let calls = set_calls("nova-h", "owner", PARKED);
    let got = fact_get(&app, "nova-h", "owner").await;
    assert_eq!(
        (
            got["record"]["entity"].as_str(),
            got["record"]["value"].as_str()
        ),
        (Some("Nova Host"), Some("infra")),
        "fixture: {got}"
    );
    check_set_hint("read nova-h owner", &got, &calls, &mut fails);
    check_refusal(&app, "nova-h", "owner", &calls, &mut fails).await;
    follow_add(
        &app, "nova-h", "owner", PARKED,
        // The read serves the canonical's scalar, never this set.
        None, &mut fails,
    )
    .await;

    // Control: a contested scalar keeps its hint, and following it settles
    // the slot.
    let first = call(
        &app,
        "memory_fact_set",
        json!({"entity": "Vega Store", "attribute": "tier", "value": "gold", "origin": "user"}),
    )
    .await;
    assert_eq!(first["action"], "inserted", "fixture: {first}");
    let parked = call(
        &app,
        "memory_fact_set",
        json!({"entity": "Vega Store", "attribute": "tier", "value": "silver", "origin": "agent"}),
    )
    .await;
    assert_eq!(parked["action"], "contested", "fixture: {parked}");
    let got = fact_get(&app, "Vega Store", "tier").await;
    let s = slot("Vega Store", "tier");
    let want = format!(
        "memory_fact_get({s}) to read the contenders; once the human decides, \
         memory_fact_resolve({s}, accept=<the human's decision>) (core tier)"
    );
    if got["record"]["correct_with"] != json!(want) {
        fails.push(format!(
            "scalar hint changed: {}, want {want:?}",
            got["record"]["correct_with"]
        ));
    }
    let out = call(
        &app,
        "memory_fact_resolve",
        json!({"entity": "Vega Store", "attribute": "tier", "accept": true}),
    )
    .await;
    if out["resolved"] != true || out["current"]["value"] != "silver" {
        fails.push(format!("accept at a scalar slot: {out}"));
    }

    assert!(
        fails.is_empty(),
        "{} mismatches:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// The `cortex` entry a search serves for a set slot, and the whole answer.
async fn searched_set(app: &crate::http::App, attribute: &str) -> (Value, Value) {
    let got = call(
        app,
        "memory_search",
        json!({"query": "who works on Atlas Cluster"}),
    )
    .await;
    let entry = got["cortex"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["attribute"] == attribute)
        .cloned()
        .unwrap_or_else(|| panic!("{attribute} is not served: {got}"));
    (entry, got)
}

/// A search shows a set slot's dispute as `memory_fact_get` does (#2278):
/// the parked value and the calls that settle it. A set nobody disputes is
/// served as settled, before, beside and after a disputed one.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_search_shows_a_contested_set_until_it_is_settled() {
    let app = fixture_app().await;
    for (attribute, member) in [("operators", "alice"), ("reviewers", "carol")] {
        let added = call(
            &app,
            "memory_set_add",
            json!({"entity": "Atlas Cluster", "attribute": attribute, "member": member}),
        )
        .await;
        assert_eq!(added["action"], "member_added", "fixture: {added}");
    }
    let settled = |at: &str, entry: &Value| {
        assert_eq!(entry["contested"], false, "{at}: {entry}");
        for key in ["contender_value", "contender_origin", "correct_with"] {
            assert!(entry.get(key).is_none(), "{at}: {key} in {entry}");
        }
    };
    let (before, got) = searched_set(&app, "operators").await;
    settled("before the park", &before);
    assert!(got.get("correction_note").is_none(), "{got}");

    assistant_join(&app, "Atlas Cluster", "operators", PARKED).await;
    let (entry, got) = searched_set(&app, "operators").await;
    assert_eq!(entry["contested"], true, "{entry}");
    assert_eq!(entry["contender_value"], PARKED, "{entry}");
    assert_eq!(entry["contender_origin"], "assistant", "{entry}");
    assert_eq!(entry["value"], before["value"], "the set itself: {entry}");
    let hint = entry["correct_with"].as_str().unwrap_or_default();
    for want in set_calls("Atlas Cluster", "operators", PARKED) {
        assert!(hint.contains(&want), "{hint:?} does not offer {want}");
    }
    assert!(got.get("correction_note").is_some(), "{got}");
    let ready = app.service.ensure_init().await.unwrap();
    let served: Value = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(
            "SELECT served_facts FROM retrieval_events ORDER BY id DESC LIMIT 1",
            &[],
        )
        .await
        .map(|r| r.get(0))
    })
    .await
    .unwrap();
    for fact in served.as_array().unwrap() {
        let disputed = fact["attribute_norm"] == "operators";
        assert_eq!(fact["contested"], disputed, "the event's record: {fact}");
    }
    settled("beside it", &searched_set(&app, "reviewers").await.0);

    let out = call(
        &app,
        "memory_fact_resolve",
        json!({"entity": "Atlas Cluster", "attribute": "operators", "accept": false}),
    )
    .await;
    assert_eq!(out["resolved"], true, "{out}");
    settled(
        "after the discard",
        &searched_set(&app, "operators").await.0,
    );
}
