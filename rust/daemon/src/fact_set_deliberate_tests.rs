//! A deliberate correction counts, through the real tools and the REST route
//! on a disposable bank: another spelling, a shorter value, the same text
//! again, and what a weaker writer's near-repeat does to the parked value.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) with the offline embedder.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::http::App;
use crate::read::fact_get::alias_tests::{call, fixture_app};

const LONG: &str = "Dana and Robin may deploy on Fridays";
const SHORT: &str = "Dana may deploy on Fridays";

async fn set(app: &Arc<App>, attribute: &str, value: &str, origin: &str) -> Value {
    let args = json!({
        "entity": "docs", "attribute": attribute, "value": value, "origin": origin,
    });
    call(app, "memory_fact_set", args).await
}

async fn add(app: &Arc<App>, member: &str) -> Value {
    let args = json!({"entity": "docs", "attribute": "files", "member": member});
    call(app, "memory_set_add", args).await
}

async fn read(app: &Arc<App>, tool: &str, attribute: &str) -> Value {
    call(app, tool, json!({"entity": "docs", "attribute": attribute})).await
}

async fn open() -> Arc<App> {
    Arc::new(fixture_app().await)
}

/// A second daemon on the same bank, after the first one has ended.
async fn reopen(app: Arc<App>) -> Arc<App> {
    app.service.release_bank().await;
    open().await
}

/// `(value, status)` of every version, oldest first.
async fn versions(app: &Arc<App>, attribute: &str) -> Vec<(String, String)> {
    let history = read(app, "memory_history", attribute).await;
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let versions = history["versions"].as_array().unwrap().iter();
    versions
        .map(|v| (text(v, "value"), text(v, "status")))
        .collect()
}

fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
    of.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// `POST /api/facts/set`.
async fn post(app: &Arc<App>, value: &str) -> Value {
    let body = json!({"entity": "docs", "attribute": "rest", "value": value}).to_string();
    let request = crate::http::tests::authed_request("POST", "/api/facts/set", Some(&body));
    let response = crate::http::handle(axum::extract::State(app.clone()), request).await;
    assert_eq!(response.status().as_u16(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await;
    serde_json::from_slice(&bytes.unwrap()).unwrap()
}

/// However often a value was repeated, a correction with the defaults
/// replaces it, through the tool and through REST (#2838). An agent still
/// parks against what the user stated.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_correction_replaces_a_value_said_many_times() {
    let app = open().await;
    for (attribute, first, then, want, left) in [
        ("port", "user", "user", "superseded", "9191"),
        ("host", "agent", "agent", "superseded", "9191"),
        ("name", "user", "agent", "contested", "8080"),
    ] {
        for _ in 0..6 {
            set(&app, attribute, "8080", first).await;
        }
        let got = set(&app, attribute, "9191", then).await;
        assert_eq!(got["action"], want, "{got}");
        let now = read(&app, "memory_fact_get", attribute).await;
        assert_eq!(now["record"]["value"], left, "{now}");
    }
    let kept = pairs(&[("8080", "superseded"), ("9191", "current")]);
    assert_eq!(versions(&app, "port").await, kept);
    for _ in 0..6 {
        post(&app, "8080").await;
    }
    let got = post(&app, "9191").await;
    assert_eq!(got["action"], "superseded", "{got}");
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_deliberate_correction_of_a_fact_counts() {
    let app = open().await;
    // Another spelling replaces, and the old one is history.
    set(&app, "manual", "docs/manual.md", "agent").await;
    let got = set(&app, "manual", "docs/MANUAL.md", "agent").await;
    assert_eq!(got["action"], "superseded", "{got}");
    assert_eq!(got["value"], "docs/MANUAL.md", "{got}");
    assert_eq!(got["supersedes_value"], "docs/manual.md", "{got}");
    assert!(got.get("note").is_none(), "{got}");
    // The same text again, outer spaces aside, only confirms.
    for same in ["docs/MANUAL.md", "  docs/MANUAL.md "] {
        let got = set(&app, "manual", same, "agent").await;
        assert_eq!(got["action"], "confirmed", "{got}");
        assert_eq!(got["value"], "docs/MANUAL.md", "{got}");
    }
    let want = pairs(&[
        ("docs/manual.md", "superseded"),
        ("docs/MANUAL.md", "current"),
    ]);
    assert_eq!(versions(&app, "manual").await, want);

    // A shorter value replaces the longer one it repeats, and the answer
    // says how to take that back.
    set(&app, "deploy", LONG, "agent").await;
    let got = set(&app, "deploy", SHORT, "agent").await;
    assert_eq!(got["action"], "superseded", "{got}");
    assert_eq!(got["supersedes_value"], LONG, "{got}");
    let note = got["note"].as_str().unwrap_or_default();
    assert!(note.contains("shares most of its words"), "{got}");
    assert!(note.contains("supersedes_value"), "{got}");
    let got = set(&app, "deploy", LONG, "agent").await;
    assert_eq!(
        (&got["action"], &got["value"]),
        (&json!("superseded"), &json!(LONG))
    );
    assert!(got.get("note").is_none(), "{got}");

    // The Console and a script take the same way.
    post(&app, "docs/manual.md").await;
    let got = post(&app, "docs/MANUAL.md").await;
    assert_eq!(got["action"], "superseded", "{got}");
    assert_eq!(got["value"], "docs/MANUAL.md", "{got}");
    assert_eq!(post(&app, "docs/MANUAL.md").await["action"], "confirmed");
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_weaker_writers_near_repeat_parks_and_names_what_it_pushed_out() {
    let app = open().await;
    set(&app, "rota", LONG, "user").await;
    let first = set(&app, "rota", "nobody deploys", "agent").await;
    assert_eq!(first["action"], "contested", "{first}");
    assert!(first.get("note").is_none(), "{first}");
    let got = set(&app, "rota", SHORT, "agent").await;
    assert_eq!(got["action"], "contested", "{got}");
    assert_eq!(got["value"], SHORT, "{got}");
    assert_eq!(got["current"]["value"], LONG, "{got}");
    assert_eq!(got["supersedes_value"], "nobody deploys", "{got}");
    let note = got["note"].as_str().unwrap_or_default();
    assert!(note.contains("one parked value"), "{got}");
    // Once more: it is parked already and pushes nothing out.
    let again = set(&app, "rota", SHORT, "agent").await;
    assert_eq!(again["action"], "contested", "{again}");
    assert!(again.get("note").is_none(), "{again}");
    let mut want = pairs(&[
        (LONG, "current"),
        ("nobody deploys", "superseded"),
        (SHORT, "contested"),
    ]);
    let mut got = versions(&app, "rota").await;
    want.sort();
    got.sort();
    assert_eq!(got, want);
    // Capitals alone park as well, and take the place of the parked spelling.
    set(&app, "guide", "docs/manual.md", "user").await;
    let got = set(&app, "guide", "docs/Manual.md", "agent").await;
    assert_eq!(got["action"], "contested", "{got}");
    let got = set(&app, "guide", "docs/MANUAL.md", "agent").await;
    assert_eq!(
        (&got["action"], &got["value"]),
        (&json!("contested"), &json!("docs/MANUAL.md"))
    );
    let args = json!({"entity": "docs", "attribute": "guide", "accept": true});
    call(&app, "memory_fact_resolve", args).await;
    let now = read(&app, "memory_fact_get", "guide").await;
    assert_eq!(now["record"]["value"], "docs/MANUAL.md", "{now}");
}

/// A dream reads a parked value, and before it promotes that one somebody
/// parks another spelling in its place, which no witness has confirmed.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_promotes_only_the_parked_value_it_looked_at() {
    let app = open().await;
    let ready = app.service.ensure_init().await.unwrap();
    let write = |value: &'static str, confidence: f64| {
        let args = json!({
            "entity": "docs", "attribute": "guide", "value": value, "confidence": confidence,
        });
        call(&app, "memory_fact_set", args)
    };
    write("the wiki", 0.99).await;
    assert_eq!(write("docs/manual.md", 0.5).await["action"], "contested");
    let parked = || {
        let store = ready.cortex.snapshot();
        let parked = store.contenders_for("docs", "guide");
        (parked[0].value.clone(), parked[0].asserted_at)
    };
    let promote = |seen: f64| {
        let mut r = crate::fact_resolve::ResolveArgs::new("docs", "guide", true);
        (r.dream, r.support) = (true, "agent".into());
        r.expect_value = Some("docs/manual.md".into());
        r.expect_parked_at = Some(seen);
        crate::fact_resolve::cortex_resolve(&app.service, &ready, r)
    };
    let (_, seen) = parked();
    assert_eq!(write("docs/MANUAL.md", 0.5).await["action"], "contested");
    let got = promote(seen).await.unwrap();
    assert_eq!(got["reason"], "contender_changed", "{got}");
    let now = read(&app, "memory_fact_get", "guide").await;
    assert_eq!(now["record"]["value"], "the wiki", "{now}");
    let (value, seen) = parked();
    assert_eq!(value, "docs/MANUAL.md");
    assert_eq!(promote(seen).await.unwrap()["resolved"], true);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_member_takes_a_new_spelling_and_keeps_it_after_a_restart() {
    let app = open().await;
    add(&app, "Docs/Manual.md").await;
    add(&app, "README").await;
    let got = add(&app, "docs/manual.md").await;
    assert_eq!(got["replaced"], "Docs/Manual.md", "{got}");
    let got = add(&app, "docs/MANUAL.md").await;
    assert_eq!(got["action"], "member_respelled", "{got}");
    assert_eq!(got["member"], "docs/MANUAL.md", "{got}");
    assert_eq!(got["replaced"], "docs/manual.md", "{got}");
    assert_eq!(got["members_count"], 2, "{got}");
    let got = add(&app, "docs/MANUAL.md").await;
    assert_eq!(got["action"], "member_confirmed", "{got}");
    assert!(got.get("replaced").is_none(), "{got}");

    // The second round reads what was saved, after a restart.
    let mut app = app;
    for restart in [false, true] {
        if restart {
            app = reopen(app).await;
        }
        let now = read(&app, "memory_fact_get", "files").await;
        let members = now["record"]["members"].as_array().unwrap().iter();
        let mut members: Vec<&str> = members.map(|m| m["value"].as_str().unwrap()).collect();
        members.sort_unstable();
        assert_eq!(members, ["README", "docs/MANUAL.md"], "{now}");
        // Every spelling is in the history, each until the next one.
        let history = read(&app, "memory_history", "files").await;
        let ended = |old: &str, new: &str| {
            let events = history["versions"].as_array().unwrap();
            let at = |value: &str, event: &str, key: &str, other: &str| {
                let found = events
                    .iter()
                    .find(|v| v["value"] == value && v["event"] == event && v[key] == other);
                found.unwrap_or_else(|| panic!("{value} {event}: {history}"))["at"].clone()
            };
            let end = at(old, "removed", "respelled_to", new);
            assert_eq!(end, at(new, "added", "respelled_from", old), "{history}");
            end.as_f64().unwrap()
        };
        let first = ended("Docs/Manual.md", "docs/manual.md");
        let second = ended("docs/manual.md", "docs/MANUAL.md");
        assert_eq!(history["count"], 6, "{history}");
        // What the list said on a day in between.
        let day = json!({"entity": "docs", "attribute": "files", "as_of": (first + second) / 2.0});
        let then = call(&app, "memory_history", day).await;
        let values = then["versions"].as_array().unwrap().iter();
        let values: Vec<_> = values
            .map(|v| (v["value"].as_str().unwrap(), v["event"].as_str().unwrap()))
            .collect();
        let want = [
            ("Docs/Manual.md", "added"),
            ("README", "added"),
            ("docs/manual.md", "added"),
            ("Docs/Manual.md", "removed"),
        ];
        assert_eq!(values, want, "{then}");
    }

    // A total never becomes a list. An add that parks beside it in the place
    // of another parked value names that one, once.
    set(&app, "pages", "32 Pages", "agent").await;
    let pages = |member: &'static str| {
        let args = json!({"entity": "docs", "attribute": "pages", "member": member});
        call(&app, "memory_set_add", args)
    };
    let got = pages("34 Pages").await;
    assert_eq!(got["action"], "contested", "{got}");
    assert!(got.get("supersedes_value").is_none(), "{got}");
    let got = pages("32 pages").await;
    assert_eq!(got["action"], "contested", "{got}");
    assert_eq!(got["supersedes_value"], "34 Pages", "{got}");
    assert!(
        got["note"]
            .as_str()
            .is_some_and(|n| n.contains("one parked value"))
    );
    let got = pages("32 pages").await;
    assert_eq!(got["action"], "contested", "{got}");
    assert!(got.get("supersedes_value").is_none(), "{got}");

    // A single value and its other spelling make a list of one.
    set(&app, "one", "docs/manual.md", "agent").await;
    let args = json!({"entity": "docs", "attribute": "one", "member": "docs/MANUAL.md"});
    let got = call(&app, "memory_set_add", args).await;
    assert_eq!(got["action"], "member_respelled", "{got}");
    assert_eq!(got["members_count"], 1, "{got}");
}
