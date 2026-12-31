//! What `memory_dream(action="rollback")` reverses, as the `dream-rollback*`
//! recordings show it: each kind of write a dream pass makes, writes made
//! after the pass, the refusals and the reversals that fail to save.
//!
//! Each pass here is the daemon's share of a recorded `dream run`: the
//! recording's notes are stored, pulled as the pass pulls them, and the
//! extractor's recorded claims and events are handed to the pass's own
//! write loop (`Pass::claim`, `Pass::write_event`), so the run is
//! journaled as a real one. No extractor is called. Expected values come
//! from the recordings; provenance is compared only by its `dream:<tier>`
//! marks, since source tokens (#2377) postdate them.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) on a disposable bank
//! with the offline embedder.

use std::collections::{BTreeMap, HashSet};

use super::*;
use crate::dream::extractor::Event;

fn caller() -> Caller {
    Caller {
        header_session: None,
        transport_session: None,
    }
}

/// The daemon's app over the fixture service, for tool calls through the
/// binder and the registered body.
fn app(svc: &Arc<Service>) -> crate::http::App {
    let principals = Arc::new(crate::auth::PrincipalStore::new());
    let board = Arc::new(crate::board::Board::new(
        svc.config.coordination.clone(),
        fixture_dsn(),
        svc.clone(),
        principals.clone(),
    ));
    svc.install(&board);
    crate::http::App::new(
        svc.clone(),
        crate::auth::EnvTokens::from_lookup(&|_| None),
        principals,
        None,
        board,
    )
}

async fn tool(app: &crate::http::App, name: &str, args: Value) -> Value {
    crate::read::fact_get::alias_tests::call(app, name, args).await
}

/// `memory_fact_set` with the tool's defaults (agent, 0.8) unless `origin`.
async fn fact(
    app: &crate::http::App,
    entity: &str,
    attribute: &str,
    value: &str,
    origin: Option<&str>,
) {
    let mut args = json!({"entity": entity, "attribute": attribute, "value": value});
    if let Some(o) = origin {
        args["origin"] = json!(o);
    }
    let out = tool(app, "memory_fact_set", args).await;
    assert!(out.get("error").is_none(), "{entity}.{attribute}: {out}");
}

/// `memory_set_add` with no origin (a member of unknown prior tier).
async fn member(app: &crate::http::App, entity: &str, attribute: &str, value: &str) {
    let out = tool(
        app,
        "memory_set_add",
        json!({"entity": entity, "attribute": attribute, "member": value}),
    )
    .await;
    assert!(
        matches!(
            out["action"].as_str(),
            Some("member_added" | "member_confirmed")
        ),
        "{entity}.{attribute}: {out}"
    );
}

/// `memory_store(text, source)`; the note must be kept.
async fn note(svc: &Arc<Service>, ready: &Arc<Ready>, text: &str, source: &str) {
    let mut args = Map::new();
    args.insert("text".into(), json!(text));
    args.insert("source".into(), json!(source));
    let out =
        crate::store::memory_store(svc, ready, &svc.config.memory, &caller(), "fixture", &args)
            .await
            .unwrap();
    assert_eq!(out["stored"], true, "{text}: {out}");
}

async fn rollback(app: &crate::http::App, run_id: Option<Value>) -> Value {
    let mut args = json!({"action": "rollback"});
    if let Some(id) = run_id {
        args["run_id"] = id;
    }
    tool(app, "memory_dream", args).await
}

/// One recorded claim: `(claim, index of the note it cites)`.
type Cited = (Claim, Option<usize>);

fn said(entity: &str, attribute: &str, value: &str, confidence: f64, src: Option<usize>) -> Cited {
    let mut c = claim(entity, attribute, value, None);
    c.confidence = confidence;
    (c, src)
}

fn op(entity: &str, attribute: &str, value: &str, op: &str, src: usize) -> Cited {
    let mut c = claim(entity, attribute, value, Some(op));
    c.confidence = 0.7;
    (c, Some(src))
}

fn event(description: &str, actor: &str, src: usize) -> (Event, usize) {
    (
        Event {
            description: description.into(),
            actor: actor.into(),
            date: None,
            date_phrase: None,
            source: Some(src),
        },
        src,
    )
}

/// One committed dream pass over `notes` (texts, as stored and pulled,
/// in that order): the extractor's recorded claims and events written by
/// the pass's own loop, then the run committed. Returns the run id.
async fn pass_over(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    notes: &[&str],
    claims: &[Cited],
    events: &[(Event, usize)],
) -> i64 {
    let pulled = {
        let _ws = ready.write.lock().await;
        crate::dream::service::pull(ready, &svc.runtime_config().dream, 50)
            .await
            .unwrap()
    };
    let all = parse_entries(&pulled);
    let entries: Vec<PEntry> = notes
        .iter()
        .map(|t| {
            let e = all
                .iter()
                .find(|e| e.text == *t)
                .unwrap_or_else(|| panic!("{t:?} was not pulled"));
            PEntry {
                text: e.text.clone(),
                db_id: e.db_id,
                source: e.source.clone(),
                episode_id: e.episode_id.clone(),
                authority: e.authority.clone(),
                distortion: e.distortion.clone(),
                saved_at: e.saved_at,
            }
        })
        .collect();
    let caller = caller();
    let run_id = start_run(ready, 0.0, notes.len() as i32, "fixture")
        .await
        .unwrap();
    let mut pass = pass(svc, ready, &caller, run_id);
    let texts: Vec<String> = entries.iter().map(|e| e.text.clone()).collect();
    pass.batch_text = texts.join("\n");
    pass.batch_has_date = gates::date_like_re().is_match(&pass.batch_text);
    pass.entries = entries;
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    for (c, src) in claims {
        let src_id = src.and_then(|i| pass.entries[i].db_id);
        pass.claim(c, src_id, *src, &known, &mut new_entities)
            .await
            .unwrap();
    }
    for (ev, src) in events {
        let src_id = pass.entries[*src].db_id;
        pass.write_event(ev, src_id).await.unwrap();
    }
    finish_run_row(
        ready,
        run_id,
        "committed",
        Some(0.0),
        claims.len() as i32,
        json!({}),
    )
    .await
    .unwrap();
    run_id
}

/// A live record as a caller relies on it: value, status, kind, support
/// tiers and `dream:<tier>` marks, sorted.
type Live = (String, String, String, Vec<String>, Vec<String>);

fn live_of(value: &str, status: &str, kind: &str, support: &[&str], marks: &[&str]) -> Live {
    let mut s: Vec<String> = support.iter().map(|t| t.to_string()).collect();
    s.sort();
    let mut m: Vec<String> = marks.iter().map(|t| format!("dream:{t}")).collect();
    m.sort();
    (value.into(), status.into(), kind.into(), s, m)
}

fn scalar(value: &str, support: &[&str], marks: &[&str]) -> Live {
    live_of(value, "current", "scalar", support, marks)
}

fn contender(value: &str, support: &[&str]) -> Live {
    live_of(value, "contested", "scalar", support, &[])
}

fn set_member(value: &str, support: &[&str], marks: &[&str]) -> Live {
    live_of(value, "current", "member", support, marks)
}

fn shaped(
    value: String,
    status: String,
    kind: String,
    support: Vec<String>,
    prov: &[String],
) -> Live {
    let mut s = support;
    s.sort();
    let mut m: Vec<String> = prov
        .iter()
        .filter(|p| p.starts_with("dream:"))
        .cloned()
        .collect();
    m.sort();
    (value, status, kind, s, m)
}

/// The slot's current and contested records in the resident cortex.
fn resident(ready: &Ready, entity: &str, attribute: &str) -> Vec<Live> {
    let key = crate::stores::cortex::slot_key(entity, attribute);
    let snap = ready.cortex.snapshot();
    let mut out: Vec<Live> = snap
        .records
        .iter()
        .filter(|r| r.key == key)
        .filter(|r| matches!(r.status.as_str(), "current" | "contested"))
        .map(|r| {
            shaped(
                r.value.clone(),
                r.status.clone(),
                r.kind.clone(),
                r.support.clone(),
                &r.provenance,
            )
        })
        .collect();
    out.sort();
    out
}

/// The same from the `facts` rows, as the next start reads them.
async fn stored(ready: &Ready, entity: &str, attribute: &str) -> Vec<Live> {
    let key = crate::stores::cortex::slot_key(entity, attribute);
    let rows = crate::txn::with_client(ready.storage.client(), |c| {
        let key = &key;
        async move {
            c.query(
                "SELECT value, status, kind, support, provenance FROM facts \
                 WHERE entity_norm = $1 AND attribute_norm = $2 \
                 AND status IN ('current', 'contested')",
                &[&key.0, &key.1],
            )
            .await
        }
    })
    .await
    .unwrap();
    let mut out: Vec<Live> = rows
        .iter()
        .map(|r| {
            let support: Vec<String> = serde_json::from_value(r.get::<_, Value>(3)).unwrap();
            let prov: Vec<String> = serde_json::from_value(r.get::<_, Value>(4)).unwrap();
            shaped(r.get(0), r.get(1), r.get(2), support, &prov)
        })
        .collect();
    out.sort();
    out
}

/// The slot holds `want`, resident and saved.
async fn holds(ready: &Ready, entity: &str, attribute: &str, mut want: Vec<Live>, context: &Value) {
    want.sort();
    assert_eq!(
        resident(ready, entity, attribute),
        want,
        "{entity}.{attribute} (resident): {context}"
    );
    assert_eq!(
        stored(ready, entity, attribute).await,
        want,
        "{entity}.{attribute} (saved): {context}"
    );
}

/// Every saved row of the slot, live or history, as `(value, status)`,
/// sorted: a reversal retires, supersedes or removes, and never deletes.
async fn history(ready: &Ready, entity: &str, attribute: &str) -> Vec<(String, String)> {
    let key = crate::stores::cortex::slot_key(entity, attribute);
    let rows = crate::txn::with_client(ready.storage.client(), |c| {
        let key = &key;
        async move {
            c.query(
                "SELECT value, status FROM facts WHERE entity_norm = $1 AND attribute_norm = $2",
                &[&key.0, &key.1],
            )
            .await
        }
    })
    .await
    .unwrap();
    let mut out: Vec<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    out.sort();
    out
}

/// The slot's saved rows are exactly `want` (`(value, status)`), as the
/// recording's bank held them after the rollback.
async fn kept(
    ready: &Ready,
    entity: &str,
    attribute: &str,
    want: &[(&str, &str)],
    context: &Value,
) {
    let mut want: Vec<(String, String)> = want
        .iter()
        .map(|(v, s)| (v.to_string(), s.to_string()))
        .collect();
    want.sort();
    assert_eq!(
        history(ready, entity, attribute).await,
        want,
        "{entity}.{attribute} (every saved row): {context}"
    );
}

/// The slot holds `want` in the resident cortex (before the rollback, when
/// the pass's writes are not all saved yet).
fn before(ready: &Ready, entity: &str, attribute: &str, mut want: Vec<Live>) {
    want.sort();
    assert_eq!(
        resident(ready, entity, attribute),
        want,
        "{entity}.{attribute} before the rollback"
    );
}

/// One `details` row: `(attribute, action, outcome)`.
type Row = (String, String, String);

/// The answer's `details` in answer order, and any re-parked contender by
/// attribute.
fn details(rolled: &Value) -> (Vec<Row>, BTreeMap<String, String>) {
    let mut rows = Vec::new();
    let mut parked = BTreeMap::new();
    for d in rolled["details"].as_array().expect("details") {
        let attribute = d["attribute"].as_str().unwrap_or("").to_string();
        rows.push((
            attribute.clone(),
            d["action"].as_str().unwrap_or("").to_string(),
            d["outcome"].as_str().unwrap_or("").to_string(),
        ));
        if let Some(v) = d.get("contender_restored").and_then(Value::as_str) {
            parked.insert(attribute, v.to_string());
        }
    }
    (rows, parked)
}

fn rows(want: &[(&str, &str, &str)]) -> Vec<Row> {
    want.iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

async fn run_status(ready: &Ready, run_id: i64) -> (String, bool) {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(
            "SELECT status, rolled_back_at IS NOT NULL FROM dream_runs WHERE id = $1",
            &[&run_id],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
    })
    .await
    .unwrap()
}

async fn chronicle_rows(ready: &Ready) -> i64 {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one("SELECT count(*) FROM chronicle_events", &[])
            .await
            .map(|r| r.get(0))
    })
    .await
    .unwrap()
}

const RUN_NOTES: [(&str, &str); 8] = [
    (
        "The deploy target region moved from staging to prod-eu this week.",
        "conversation",
    ),
    ("Bob still drinks green tea every morning.", "conversation"),
    ("Alice is now the billing manager.", "claude"),
    (
        "The staging database was upgraded to PostgreSQL 17 on 2026-09-03.",
        "conversation",
    ),
    (
        "Release runbook: a changelog entry is now required, and the signed tag \
         requirement was dropped.",
        "tool",
    ),
    ("Never deploy on Fridays.", "claude"),
    (
        "Carol said the deployment target for the EU launch is prod-eu.",
        "conversation",
    ),
    (
        "Dana manages the payments team and the ledger database.",
        "conversation",
    ),
];

/// `dream-rollback`: the `dream-run` pass (a supersede over an agent fact,
/// a confirm that raised the tier, a contest against a user fact, a set
/// add and remove, inserts at the user and agent tiers, a confirm at the
/// same tier, two chronicle events), rolled back. The refusals around it:
/// no committed run before the pass, a stale `run_id` (also one beyond
/// i64), and no committed run once it is rolled back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_reverses_each_write_of_the_recorded_dream_pass() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    assert_eq!(
        rollback(&app, None).await,
        json!({"error": "no_committed_run"})
    );
    fact(&app, "Deploy Target", "region", "staging", None).await;
    fact(&app, "Bob", "drink", "green tea", None).await;
    fact(&app, "Alice", "role", "billing lead", Some("user")).await;
    member(&app, "Release Runbook", "requirements", "signed tag").await;
    fact(&app, "CI Cache", "host", "build-02", None).await;
    fact(&app, "Staging DB", "version", "PostgreSQL 16", None).await;
    for (text, source) in RUN_NOTES {
        note(&svc, &ready, text, source).await;
    }
    let texts: Vec<&str> = RUN_NOTES.iter().map(|(t, _)| *t).collect();
    let run_id = pass_over(
        &svc,
        &ready,
        &texts,
        &[
            said("Deploy Target", "region", "prod-eu", 0.9, Some(0)),
            said("Bob", "drink", "green tea", 0.8, Some(1)),
            said("Alice", "role", "billing manager", 0.8, Some(2)),
            said("Staging DB", "version", "PostgreSQL 17", 0.9, Some(3)),
            op(
                "Release Runbook",
                "requirements",
                "changelog entry",
                "add",
                4,
            ),
            op("Release Runbook", "requirements", "signed tag", "remove", 4),
            said("Dana", "team", "payments team", 0.7, Some(7)),
            said("Ledger DB", "engine", "PostgreSQL", 0.7, None),
            said("CI Cache", "host", "build-02", 0.7, None),
        ],
        &[
            event("Staging database upgraded to PostgreSQL 17", "", 3),
            event("Deploy target moved to prod-eu", "team", 0),
        ],
    )
    .await;

    // The pass as the recording shows it, so a fixture that wrote at the
    // wrong tier fails here rather than passing the rollback vacuously.
    before(
        &ready,
        "Deploy Target",
        "region",
        vec![scalar("prod-eu", &["user"], &["user"])],
    );
    before(
        &ready,
        "Bob",
        "drink",
        vec![scalar("green tea", &["agent", "user"], &["user"])],
    );
    before(
        &ready,
        "Alice",
        "role",
        vec![
            scalar("billing lead", &["user"], &[]),
            contender("billing manager", &["agent"]),
        ],
    );
    before(
        &ready,
        "Staging DB",
        "version",
        vec![scalar("PostgreSQL 17", &["user"], &["user"])],
    );
    before(
        &ready,
        "Release Runbook",
        "requirements",
        vec![set_member("changelog entry", &["action"], &["action"])],
    );
    before(
        &ready,
        "Dana",
        "team",
        vec![scalar("payments team", &["user"], &["user"])],
    );
    before(
        &ready,
        "Ledger DB",
        "engine",
        vec![scalar("PostgreSQL", &["agent"], &[])],
    );
    before(
        &ready,
        "CI Cache",
        "host",
        vec![scalar("build-02", &["agent"], &[])],
    );
    assert_eq!(chronicle_rows(&ready).await, 2);

    for stale in [json!(999), json!(9_223_372_036_854_775_808_u64)] {
        assert_eq!(
            rollback(&app, Some(stale.clone())).await,
            json!({"error": "stale_run_id", "latest": run_id}),
            "run_id {stale}"
        );
    }
    let rolled = rollback(&app, None).await;
    let (got, parked) = details(&rolled);
    assert_eq!(
        got,
        rows(&[
            ("event", "event_inserted", "reverted"),
            ("event", "event_inserted", "reverted"),
            ("host", "confirmed", "skipped:confirmed"),
            ("engine", "inserted", "reverted"),
            ("team", "inserted", "reverted"),
            ("requirements", "member_removed", "reverted"),
            ("requirements", "member_added", "reverted"),
            ("version", "superseded", "reverted"),
            ("role", "contested", "reverted"),
            ("drink", "confirmed", "reverted"),
            ("region", "superseded", "reverted"),
        ]),
        "{rolled}"
    );
    assert!(parked.is_empty(), "{rolled}");
    assert_eq!(rolled["run_id"], run_id, "{rolled}");
    assert_eq!(
        (&rolled["reverted"], &rolled["skipped"], &rolled["partial"]),
        (&json!(10), &json!(1), &json!(0)),
        "{rolled}"
    );

    holds(
        &ready,
        "Deploy Target",
        "region",
        vec![scalar("staging", &["agent"], &[])],
        &rolled,
    )
    .await;
    // The tier the confirm raised is taken back; the value stays.
    holds(
        &ready,
        "Bob",
        "drink",
        vec![scalar("green tea", &["agent"], &[])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Alice",
        "role",
        vec![scalar("billing lead", &["user"], &[])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Staging DB",
        "version",
        vec![scalar("PostgreSQL 16", &["agent"], &[])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Release Runbook",
        "requirements",
        vec![set_member("signed tag", &[], &[])],
        &rolled,
    )
    .await;
    holds(&ready, "Dana", "team", vec![], &rolled).await;
    holds(&ready, "Ledger DB", "engine", vec![], &rolled).await;
    holds(
        &ready,
        "CI Cache",
        "host",
        vec![scalar("build-02", &["agent"], &[])],
        &rolled,
    )
    .await;
    // Nothing is deleted but the run's chronicle events: inserts are
    // retired, replaced values superseded, members removed, as the
    // recording's bank kept them.
    for (entity, attribute, want) in [
        (
            "Deploy Target",
            "region",
            &[
                ("prod-eu", "superseded"),
                ("staging", "current"),
                ("staging", "superseded"),
            ][..],
        ),
        ("Bob", "drink", &[("green tea", "current")][..]),
        (
            "Alice",
            "role",
            &[("billing lead", "current"), ("billing manager", "retired")][..],
        ),
        (
            "Staging DB",
            "version",
            &[
                ("PostgreSQL 16", "current"),
                ("PostgreSQL 16", "superseded"),
                ("PostgreSQL 17", "superseded"),
            ][..],
        ),
        (
            "Release Runbook",
            "requirements",
            &[
                ("changelog entry", "removed"),
                ("signed tag", "current"),
                ("signed tag", "removed"),
            ][..],
        ),
        ("Dana", "team", &[("payments team", "retired")][..]),
        ("Ledger DB", "engine", &[("PostgreSQL", "retired")][..]),
    ] {
        kept(&ready, entity, attribute, want, &rolled).await;
    }
    assert_eq!(chronicle_rows(&ready).await, 0, "{rolled}");
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
    assert_eq!(
        rollback(&app, None).await,
        json!({"error": "no_committed_run"})
    );
}

/// `dream-rollback-convert`: a member add that turned a scalar into a set
/// (the sole survivor unwinds the conversion), a user-tier supersede that
/// settled the contender an earlier pass parked (the previous value is
/// written back and the contender parked again), and a removed member
/// added back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_unwinds_a_conversion_reparks_a_settled_contender_and_restores_a_member() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Build Host", "OS", "Debian 12", None).await;
    fact(&app, "Cache Node", "port", "6379", None).await;
    member(&app, "Team", "members", "Gina").await;
    member(&app, "Team", "members", "Hank").await;
    let park = "Maybe the Cache Node port is 6380.";
    note(&svc, &ready, park, "conversation").await;
    let mut parked = said("Cache Node", "port", "6380", 0.7, Some(0));
    parked.0.speaker = Some("assistant".into());
    pass_over(&svc, &ready, &[park], &[parked], &[]).await;
    before(
        &ready,
        "Cache Node",
        "port",
        vec![
            scalar("6379", &["agent"], &[]),
            contender("6380", &["assistant"]),
        ],
    );
    let notes = [
        "Build Host OS now also includes Ubuntu 24.04.",
        "The Cache Node port is 6380 now.",
        "Hank left the Team members list.",
    ];
    for text in notes {
        note(&svc, &ready, text, "conversation").await;
    }
    let run_id = pass_over(
        &svc,
        &ready,
        &notes,
        &[
            op("Build Host", "OS", "Ubuntu 24.04", "add", 0),
            said("Cache Node", "port", "6380", 0.9, Some(1)),
            op("Team", "members", "Hank", "remove", 2),
        ],
        &[],
    )
    .await;
    before(
        &ready,
        "Build Host",
        "OS",
        vec![
            set_member("Debian 12", &["agent"], &[]),
            set_member("Ubuntu 24.04", &["user"], &["user"]),
        ],
    );
    before(
        &ready,
        "Cache Node",
        "port",
        vec![scalar("6380", &["user"], &["user"])],
    );
    before(
        &ready,
        "Team",
        "members",
        vec![set_member("Gina", &[], &[])],
    );

    let rolled = rollback(&app, None).await;
    let (got, parked) = details(&rolled);
    assert_eq!(
        got,
        rows(&[
            ("members", "member_removed", "reverted"),
            ("port", "superseded", "reverted"),
            ("OS", "member_added", "reverted"),
        ]),
        "{rolled}"
    );
    assert_eq!(
        parked,
        BTreeMap::from([("port".to_string(), "6380".to_string())]),
        "{rolled}"
    );
    assert_eq!(rolled["run_id"], run_id, "{rolled}");
    holds(
        &ready,
        "Build Host",
        "OS",
        vec![scalar("Debian 12", &["agent"], &[])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Cache Node",
        "port",
        vec![
            scalar("6379", &["agent"], &[]),
            contender("6380", &["assistant"]),
        ],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Team",
        "members",
        vec![set_member("Gina", &[], &[]), set_member("Hank", &[], &[])],
        &rolled,
    )
    .await;
    // The unwound conversion and the re-parked contender keep their audit
    // rows, as the recording's bank did.
    kept(
        &ready,
        "Build Host",
        "OS",
        &[
            ("Debian 12", "current"),
            ("Debian 12", "removed"),
            ("Debian 12", "superseded"),
            ("Ubuntu 24.04", "removed"),
        ],
        &rolled,
    )
    .await;
    kept(
        &ready,
        "Cache Node",
        "port",
        &[
            ("6379", "current"),
            ("6379", "superseded"),
            ("6380", "contested"),
            ("6380", "superseded"),
        ],
        &rolled,
    )
    .await;
    kept(
        &ready,
        "Team",
        "members",
        &[
            ("Gina", "current"),
            ("Hank", "current"),
            ("Hank", "removed"),
        ],
        &rolled,
    )
    .await;
}

/// `dream-rollback-later`: direct writes between the pass and the
/// rollback. The previous value the user reasserted comes back with both
/// tiers; a superseded slot since turned into a set refuses the rewrite
/// (`partial:error:ValueError`) and the replay goes on; a confirmed value
/// changed since is left (`skipped:superseded_by_later`); a confirmed
/// member of unknown prior tier is left (`skipped:confirmed`); a confirm
/// that turned a scalar into a set loses its raised tier but keeps the set
/// (`partial:set_retained`), as does a converted set that gained another
/// member.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_respects_writes_made_after_the_pass() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Proxy", "port", "8080", None).await;
    fact(&app, "Queue", "backend", "redis", None).await;
    member(&app, "Team", "members", "Gina").await;
    fact(&app, "Runner", "OS", "Fedora 40", None).await;
    fact(&app, "Bob", "drink", "green tea", None).await;
    fact(&app, "Host", "OS", "Debian 12", None).await;
    let notes = [
        "The Queue backend is rabbitmq now.",
        "The Proxy port is 9090 now.",
        "Gina is on the Team members list.",
        "Bob still drinks green tea every morning.",
        "Host OS now also includes Ubuntu 24.04.",
        "The Runner OS includes Fedora 40.",
    ];
    for text in notes {
        note(&svc, &ready, text, "conversation").await;
    }
    let run_id = pass_over(
        &svc,
        &ready,
        &notes,
        &[
            said("Queue", "backend", "rabbitmq", 0.9, Some(0)),
            said("Proxy", "port", "9090", 0.9, Some(1)),
            op("Team", "members", "Gina", "add", 2),
            said("Bob", "drink", "green tea", 0.8, Some(3)),
            op("Host", "OS", "Ubuntu 24.04", "add", 4),
            op("Runner", "OS", "Fedora 40", "add", 5),
        ],
        &[],
    )
    .await;
    before(
        &ready,
        "Proxy",
        "port",
        vec![scalar("9090", &["user"], &["user"])],
    );
    before(
        &ready,
        "Runner",
        "OS",
        vec![set_member("Fedora 40", &["agent", "user"], &["user"])],
    );
    before(
        &ready,
        "Team",
        "members",
        vec![set_member("Gina", &["user"], &["user"])],
    );
    fact(&app, "Proxy", "port", "8080", Some("user")).await;
    member(&app, "Queue", "backend", "kafka").await;
    fact(&app, "Bob", "drink", "coffee", Some("user")).await;
    member(&app, "Host", "OS", "Alpine").await;

    let rolled = rollback(&app, None).await;
    let (got, _) = details(&rolled);
    assert_eq!(
        got,
        rows(&[
            ("OS", "member_confirmed", "partial:set_retained"),
            ("OS", "member_added", "partial:set_retained"),
            ("drink", "confirmed", "skipped:superseded_by_later"),
            ("members", "member_confirmed", "skipped:confirmed"),
            ("port", "superseded", "reverted"),
            ("backend", "superseded", "skipped:superseded_by_later"),
        ]),
        "{rolled}"
    );
    assert_eq!(rolled["run_id"], run_id, "{rolled}");
    assert_eq!(
        (&rolled["reverted"], &rolled["skipped"], &rolled["partial"]),
        (&json!(1), &json!(3), &json!(2)),
        "{rolled}"
    );
    holds(
        &ready,
        "Proxy",
        "port",
        vec![scalar("8080", &["agent", "user"], &[])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Queue",
        "backend",
        vec![
            set_member("rabbitmq", &["user"], &["user"]),
            set_member("kafka", &[], &[]),
        ],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Team",
        "members",
        vec![set_member("Gina", &["user"], &["user"])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Bob",
        "drink",
        vec![scalar("coffee", &["user"], &[])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Host",
        "OS",
        vec![
            set_member("Debian 12", &["agent"], &[]),
            set_member("Alpine", &[], &[]),
        ],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Runner",
        "OS",
        vec![set_member("Fedora 40", &["agent"], &[])],
        &rolled,
    )
    .await;
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
}

const GATE_NOTES: [(&str, &str); 3] = [
    ("The cache eviction policy is LRU now.", "claude"),
    ("Cache eviction runs LRU, as noted before.", "claude"),
    ("Confirmed: the cache eviction policy is LRU.", "tool"),
];

/// `dream-rollback-gates` (no value before) and `dream-rollback-gates-prev`
/// (FIFO before): the consolidation quarantine parks a low-trust sighting,
/// holds the same witness, and promotes on an independent trusted one. The
/// rollback reverses the promotion like an insert onto an empty slot, and
/// by writing the previous value back over one; the two parked sightings
/// are gone with it (`skipped:already_gone`).
async fn a_rollback_reverses_a_quarantine_promotion(previous: Option<&str>) {
    let (svc, ready) = fixture_service_with(|c| c.dream.quarantine_low_trust = true).await;
    let app = app(&svc);
    if let Some(v) = previous {
        fact(&app, "Cache", "eviction", v, None).await;
    }
    for (text, source) in GATE_NOTES {
        note(&svc, &ready, text, source).await;
    }
    let texts: Vec<&str> = GATE_NOTES.iter().map(|(t, _)| *t).collect();
    let run_id = pass_over(
        &svc,
        &ready,
        &texts,
        &[
            said("Cache", "eviction", "LRU", 0.7, Some(0)),
            said("Cache", "eviction", "LRU", 0.7, Some(1)),
            said("Cache", "eviction", "LRU", 0.7, Some(2)),
        ],
        &[],
    )
    .await;
    before(
        &ready,
        "Cache",
        "eviction",
        vec![scalar("LRU", &["action", "agent"], &["action"])],
    );
    let rolled = rollback(&app, None).await;
    let (got, _) = details(&rolled);
    assert_eq!(
        got,
        rows(&[
            ("eviction", "quarantine_promoted", "reverted"),
            ("eviction", "contested", "skipped:already_gone"),
            ("eviction", "contested", "skipped:already_gone"),
        ]),
        "{rolled}"
    );
    assert_eq!(rolled["run_id"], run_id, "{rolled}");
    let want = match previous {
        Some(v) => vec![scalar(v, &["agent"], &[])],
        None => vec![],
    };
    holds(&ready, "Cache", "eviction", want, &rolled).await;
    // The promoted value is retired, or superseded by the value written
    // back; the parked sightings it absorbed leave no row of their own.
    let history: Vec<(&str, &str)> = match previous {
        Some(v) => vec![(v, "current"), (v, "superseded"), ("LRU", "superseded")],
        None => vec![("LRU", "retired")],
    };
    kept(&ready, "Cache", "eviction", &history, &rolled).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_retires_a_quarantine_promotion_onto_an_empty_slot() {
    a_rollback_reverses_a_quarantine_promotion(None).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_restores_the_value_a_quarantine_promotion_replaced() {
    a_rollback_reverses_a_quarantine_promotion(Some("FIFO")).await;
}

/// A dream decides to promote a parked value; before it does, somebody may
/// write that value in other capitals. Returns the current value and what
/// is parked after the dream.
async fn a_promotion_after(written_between: bool) -> (Option<String>, Vec<String>) {
    let (svc, ready) = fixture_service_with(|c| c.dream.quarantine_low_trust = true).await;
    let app = app(&svc);
    let set = |value: &'static str, confidence: f64| {
        let args = json!({
            "entity": "Cache", "attribute": "eviction",
            "value": value, "confidence": confidence,
        });
        tool(&app, "memory_fact_set", args)
    };
    set("FIFO", 0.99).await;
    for (text, source) in GATE_NOTES {
        note(&svc, &ready, text, source).await;
    }
    let texts: Vec<&str> = GATE_NOTES.iter().map(|(t, _)| *t).collect();
    let (reached, promoting) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    *svc.promote_gate.lock().unwrap() = Some((reached, released));
    let claims = [
        said("Cache", "eviction", "LRU", 0.7, Some(0)),
        said("Cache", "eviction", "LRU", 0.7, Some(2)),
    ];
    let between = async {
        promoting.await.expect("the dream promotes");
        if written_between {
            let got = set("lru", 0.5).await;
            assert_eq!(got["action"], "contested", "{got}");
        }
        release.send(()).unwrap();
    };
    tokio::join!(pass_over(&svc, &ready, &texts, &claims, &[]), between);
    let store = ready.cortex.snapshot();
    let current = store.lookup("Cache", "eviction").map(|r| r.value.clone());
    let parked: Vec<String> = store
        .contenders_for("Cache", "eviction")
        .iter()
        .map(|r| r.value.clone())
        .collect();
    (current, parked)
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_does_not_promote_a_spelling_written_after_it_looked() {
    let (current, parked) = a_promotion_after(true).await;
    assert_eq!(current.as_deref(), Some("FIFO"));
    assert_eq!(parked, ["lru"]);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_promotes_the_parked_value_nobody_changed_meanwhile() {
    let (current, parked) = a_promotion_after(false).await;
    assert_eq!(current.as_deref(), Some("LRU"));
    assert!(parked.is_empty(), "{parked:?}");
}

/// `dream-rollback-refused`: a newer failed or running run refuses the
/// rollback of the latest committed one, naming them; a `run_id` that is
/// not the latest committed run is stale, naming the latest; nothing is
/// rolled back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_is_refused_behind_a_newer_failed_or_running_run() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    crate::txn::run(ready.storage.client(), |c| async move {
        c.execute(
            "INSERT INTO dream_runs (id, started_at, finished_at, cursor_before, status) \
             VALUES (5, 1, 2, 0, 'committed'), (6, 3, NULL, 0, 'failed'), \
             (7, 4, NULL, 0, 'running')",
            &[],
        )
        .await
    })
    .await
    .unwrap();
    let blocked = json!({"error": "newer_unjournaled_runs",
                         "runs": [{"id": 6, "status": "failed"}, {"id": 7, "status": "running"}]});
    assert_eq!(rollback(&app, None).await, blocked);
    assert_eq!(
        rollback(&app, Some(json!(6))).await,
        json!({"error": "stale_run_id", "latest": 5})
    );
    assert_eq!(rollback(&app, Some(json!(5))).await, blocked);
    assert_eq!(run_status(&ready, 5).await, ("committed".into(), false));
}

/// `dream-rollback-persistence`: a reversal whose save fails, and a
/// chronicle delete the database refuses (SQLSTATE 22012), are each
/// reported on every row of the slot or event they concern
/// (`partial:error:PersistenceError`, `partial:error:DivisionByZero`), which
/// is left as it was, while the later reversals go on. The run stays
/// committed and the next undo does the rest (#2721).
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_reports_a_failed_save_or_delete_and_the_next_one_finishes_it() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Deploy Target", "region", "staging", None).await;
    member(&app, "Release Runbook", "requirements", "signed tag").await;
    for (text, source) in [RUN_NOTES[0], RUN_NOTES[3], RUN_NOTES[4]] {
        note(&svc, &ready, text, source).await;
    }
    let texts = [RUN_NOTES[0].0, RUN_NOTES[3].0, RUN_NOTES[4].0];
    let run_id = pass_over(
        &svc,
        &ready,
        &texts,
        &[
            said("Deploy Target", "region", "prod-eu", 0.9, Some(0)),
            op(
                "Release Runbook",
                "requirements",
                "changelog entry",
                "add",
                2,
            ),
            op("Release Runbook", "requirements", "signed tag", "remove", 2),
        ],
        &[
            event("Staging database upgraded to PostgreSQL 17", "", 1),
            event("Deploy target moved to prod-eu", "team", 0),
        ],
    )
    .await;
    // Save every slot the pass dirtied, so the first `facts` insert after
    // the triggers is the rollback's own.
    {
        let _ws = ready.write.lock().await;
        crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    }
    crate::txn::run(ready.storage.client(), |c| async move {
        c.batch_execute(
            "CREATE SEQUENCE rollback_fail_once; \
             CREATE FUNCTION rollback_fail_once() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NOT (SELECT is_called FROM rollback_fail_once) THEN \
             PERFORM nextval('rollback_fail_once'); \
             RAISE EXCEPTION 'fixture cortex save failure'; END IF; RETURN NEW; END $$; \
             CREATE TRIGGER rollback_fail_once BEFORE INSERT ON facts \
             FOR EACH ROW EXECUTE FUNCTION rollback_fail_once(); \
             CREATE SEQUENCE rollback_event_fail_once; \
             CREATE FUNCTION rollback_event_fail_once() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NOT (SELECT is_called FROM rollback_event_fail_once) THEN \
             PERFORM nextval('rollback_event_fail_once'); \
             RAISE EXCEPTION 'fixture chronicle delete failure' USING ERRCODE = '22012'; \
             END IF; RETURN OLD; END $$; \
             CREATE TRIGGER rollback_event_fail_once BEFORE DELETE ON chronicle_events \
             FOR EACH ROW EXECUTE FUNCTION rollback_event_fail_once()",
        )
        .await
    })
    .await
    .unwrap();

    let rolled = rollback(&app, None).await;
    let (got, _) = details(&rolled);
    // The first chronicle delete fails with the database's own class and the
    // list's save with the save wrapper's; every other row reverts.
    assert_eq!(
        got,
        rows(&[
            ("event", "event_inserted", "partial:error:DivisionByZero"),
            ("event", "event_inserted", "reverted"),
            (
                "requirements",
                "member_removed",
                "partial:error:PersistenceError"
            ),
            (
                "requirements",
                "member_added",
                "partial:error:PersistenceError"
            ),
            ("region", "superseded", "reverted"),
        ]),
        "{rolled}"
    );
    assert_eq!(
        (&rolled["reverted"], &rolled["skipped"], &rolled["partial"]),
        (&json!(2), &json!(0), &json!(3)),
        "{rolled}"
    );
    // The failed delete is the `team` event's and the reverted one the
    // `user` event's, so the row left is the team's.
    let events: Vec<&str> = rolled["details"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["action"] == "event_inserted")
        .map(|d| d["entity"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(events, ["team", "user"], "{rolled}");
    let left = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query("SELECT actor, description FROM chronicle_events", &[])
            .await
    })
    .await
    .unwrap();
    let left: Vec<(String, String)> = left.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(
        left,
        [(
            "team".to_string(),
            "Deploy target moved to prod-eu".to_string()
        )],
        "{rolled}"
    );
    assert_eq!(rolled["finished"], false, "{rolled}");
    assert_eq!(
        run_status(&ready, run_id).await,
        ("committed".into(), false)
    );
    holds(
        &ready,
        "Release Runbook",
        "requirements",
        vec![set_member("changelog entry", &["action"], &["action"])],
        &rolled,
    )
    .await;

    let rolled = rollback(&app, Some(json!(run_id))).await;
    let (got, _) = details(&rolled);
    assert_eq!(
        got,
        rows(&[
            ("event", "event_inserted", "reverted"),
            ("requirements", "member_removed", "reverted"),
            ("requirements", "member_added", "reverted"),
        ]),
        "{rolled}"
    );
    assert_eq!(rolled["done_by_an_earlier_undo"], 2, "{rolled}");
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
    holds(
        &ready,
        "Deploy Target",
        "region",
        vec![scalar("staging", &["agent"], &[])],
        &rolled,
    )
    .await;
    holds(
        &ready,
        "Release Runbook",
        "requirements",
        vec![set_member("signed tag", &[], &[])],
        &rolled,
    )
    .await;
    kept(
        &ready,
        "Deploy Target",
        "region",
        &[
            ("prod-eu", "superseded"),
            ("staging", "current"),
            ("staging", "superseded"),
        ],
        &rolled,
    )
    .await;
    kept(
        &ready,
        "Release Runbook",
        "requirements",
        &[
            ("changelog entry", "removed"),
            ("signed tag", "current"),
            ("signed tag", "removed"),
        ],
        &rolled,
    )
    .await;
}

#[path = "rollback_later_tests.rs"]
mod later;

#[path = "random_bank_tests.rs"]
mod random_bank;

#[path = "older_note_tests.rs"]
mod older_note;
