//! A live `/api/config` patch reaches the code that acts on it, on a running
//! service over a disposable bank, without a restart. Each test takes the
//! consumer's action at the boot value first (the control: nothing moves),
//! patches through `write_config` as the Console does, and takes the same
//! action again, which now follows the new value. Every expected value is
//! what the w2e scenarios `config-live-*`
//! (`rust/daemon/harness/w2e_live_config.py`) recorded.
//!
//! The running settings are one snapshot (`Service::runtime_config`) that a
//! patch replaces. Each consumer here reads it when it acts, so the
//! interleave these tests cover is a patch between two actions: write, then
//! the next action reads. A patch that lands while compaction is preparing
//! is `service::tests::compaction_keeps_one_policy_when_a_patch_arrives_during_initialization`.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each.

use serde_json::{Value, json};

use crate::store::gate_tests::execute_at;
use crate::store::gate_tests::{Fixture, call, count, execute, open, place, query_row};

/// The live settings these tests see at work.
pub(super) const SEEN: [&str; 7] = [
    "memory.surprise_threshold",
    "memory.compaction.enabled",
    "memory.compaction.keep_per_slot",
    "memory.compaction.min_age_days",
    "memory.retrieval_log.retention_days",
    "memory.lessons.signal_retention_days",
    "memory.dream.runs_keep",
];

const QUIET: &str = "memory:\n  dream:\n    enabled: false\n    sweep_interval_seconds: 1\n";

/// One patch, as the Console sends it: applied live, nothing left for a
/// restart.
fn patch(f: &Fixture, path: &str, value: Value) {
    let mut body = serde_json::Map::new();
    body.insert(path.to_string(), value);
    let answer = super::write_config(&f.svc, &|_| None, &Value::Object(body))
        .unwrap_or_else(|e| panic!("{path}: {e:?}"));
    assert_eq!(answer["applied"], json!([path]), "{answer}");
    assert_eq!(answer["restart_required"], json!([]), "{answer}");
}

/// One maintenance sweep tick, as the background loop runs it.
async fn sweep(f: &Fixture) {
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    crate::background::Duties::sweep(f.svc.as_ref(), stopped)
        .await
        .unwrap();
}

/// The slot's stored values, by value.
async fn slot_values(f: &Fixture) -> Vec<(String, String)> {
    crate::txn::with_client(f.ready.storage.client(), |c| async move {
        c.query(
            "SELECT value, status FROM facts WHERE entity_norm = 'live-config-host' \
             AND attribute_norm = 'os' ORDER BY value",
            &[],
        )
        .await
        .map(|rows| rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    })
    .await
    .unwrap()
}

fn resident_count(f: &Fixture) -> usize {
    let key = crate::stores::cortex::slot_key("Live Config Host", "OS");
    f.ready
        .cortex
        .snapshot()
        .records
        .iter()
        .filter(|r| r.key() == &key)
        .count()
}

/// `config-live-compaction-<field>`: a slot with a current value and three
/// superseded 100 days ago; boot with `field` at `boot` (the other two at
/// enabled, keep 1, 30 days), then patch it to `applied`.
async fn compaction_follows_a_live_patch(field: &str, boot: &str, applied: Value) {
    let mut settings = vec![
        ("enabled", "true"),
        ("keep_per_slot", "1"),
        ("min_age_days", "30"),
    ];
    for s in &mut settings {
        if s.0 == field {
            s.1 = boot;
        }
    }
    let yaml = format!(
        "{QUIET}  compaction:\n{}",
        settings
            .iter()
            .map(|(k, v)| format!("    {k}: {v}\n"))
            .collect::<String>()
    );
    let f = open(&format!("config-live-compaction-{field}"), &yaml).await;
    assert!(
        !f.svc.runtime_config().dream.enabled,
        "fixture: no dream ticks"
    );
    for v in ["9", "10", "11", "12"] {
        let out = call(
            &f.app,
            "memory_fact_set",
            json!({"entity": "Live Config Host", "attribute": "OS", "value": v}),
        )
        .await;
        assert!(out.get("error").is_none(), "fixture: {out}");
    }
    // As the recording seeds it: the superseded rows aged 100 days in
    // PostgreSQL, then the bank reopened by a fresh service, as its restart
    // did. Each row is dated from one reading of the clock the sweep reads,
    // in value order (9 oldest, 11 newest), so which one compaction keeps
    // does not rest on the order the writes happened to get.
    execute_at(
        &f.ready,
        "UPDATE facts SET superseded_at = $1::float8 - 100 * 86400 - (12 - value::int) \
         WHERE entity_norm = 'live-config-host' AND attribute_norm = 'os' \
         AND status = 'superseded'",
        crate::episodes::now(),
    )
    .await;
    let f = f.reopen().await;
    let all = [
        ("10".to_string(), "superseded".to_string()),
        ("11".to_string(), "superseded".to_string()),
        ("12".to_string(), "current".to_string()),
        ("9".to_string(), "superseded".to_string()),
    ];
    assert_eq!(slot_values(&f).await, all, "fixture");

    sweep(&f).await;
    assert_eq!(
        slot_values(&f).await,
        all,
        "{field} at its boot value {boot}"
    );
    assert_eq!(resident_count(&f), 4, "{field} at its boot value {boot}");

    patch(&f, &format!("memory.compaction.{field}"), applied.clone());
    sweep(&f).await;
    let kept = [
        ("11".to_string(), "superseded".to_string()),
        ("12".to_string(), "current".to_string()),
    ];
    assert_eq!(slot_values(&f).await, kept, "{field} patched to {applied}");
    assert_eq!(resident_count(&f), 2, "{field} patched to {applied}");
}

/// Clock margin: the compaction sweep reads the real clock; rows are seeded
/// 100 days old against thresholds of 30 days, so only a clock step of more than
/// 70 days inside the test could change the result.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn compaction_enabled_by_a_live_patch_compacts_on_the_next_sweep() {
    compaction_follows_a_live_patch("enabled", "false", json!(true)).await;
}

/// Clock margin: the compaction sweep reads the real clock; rows are seeded
/// 100 days old against thresholds of 30 days, so only a clock step of more than
/// 70 days inside the test could change the result.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn keep_per_slot_lowered_by_a_live_patch_compacts_on_the_next_sweep() {
    compaction_follows_a_live_patch("keep_per_slot", "3", json!(1)).await;
}

/// Clock margin: the compaction sweep reads the real clock; rows are seeded
/// 100 days old against thresholds of 30 and 365 days, so only a clock step of more than
/// 70 days inside the test could change the result.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn min_age_days_lowered_by_a_live_patch_compacts_on_the_next_sweep() {
    compaction_follows_a_live_patch("min_age_days", "365", json!(30)).await;
}

/// `config-live-runs-keep` and `config-live-retrieval-retention`, which the
/// same sweep acts on: each patch moves its own prune and leaves the other
/// at its boot value.
///
/// Clock margin: the retrieval prune reads the real clock; the query row is
/// seeded 100 days old against 365 and 30 days, so only a clock step of more
/// than 70 days inside the test could change the result (`runs_keep` counts
/// rows, not time).
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn runs_keep_and_retrieval_retention_follow_live_patches() {
    let f = open(
        "config-live-runs-retrieval",
        &format!("{QUIET}  retrieval_log:\n    retention_days: 365\n"),
    )
    .await;
    assert_eq!(f.svc.runtime_config().dream.runs_keep, 50);
    assert_eq!(f.svc.config.memory.retrieval_retention_days, 365.0);
    execute(
        &f.ready,
        "INSERT INTO dream_runs (started_at, cursor_before, status) \
         SELECT 100 + n, 0, 'committed' FROM generate_series(1, 5) n",
    )
    .await;
    execute_at(
        &f.ready,
        "INSERT INTO retrieval_events (query_text, origin, served, created_at) \
         VALUES ('old fixture query', 'search', '[]', $1::float8 - 100 * 86400)",
        crate::episodes::now(),
    )
    .await;
    const RUNS: &str = "SELECT count(*) FROM dream_runs";
    const OLD: &str =
        "SELECT count(*) FROM retrieval_events WHERE query_text = 'old fixture query'";

    sweep(&f).await;
    assert_eq!(
        count(&f.ready, RUNS).await,
        5,
        "runs_keep at its boot value 50"
    );
    assert_eq!(
        count(&f.ready, OLD).await,
        1,
        "retention at its boot value 365"
    );

    patch(&f, "memory.dream.runs_keep", json!(1));
    sweep(&f).await;
    assert_eq!(count(&f.ready, RUNS).await, 1, "runs_keep patched to 1");
    assert_eq!(count(&f.ready, OLD).await, 1, "retention still 365");

    patch(&f, "memory.retrieval_log.retention_days", json!(30));
    sweep(&f).await;
    assert_eq!(count(&f.ready, OLD).await, 0, "retention patched to 30");
}

/// A prune that PostgreSQL refuses changes nothing, not even the state of a
/// run left behind a day ago; the next sweep does all of it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_refused_prune_changes_nothing_and_the_next_sweep_does_it() {
    let f = open("refused-prune", &format!("{QUIET}    runs_keep: 1\n")).await;
    execute_at(
        &f.ready,
        "INSERT INTO dream_runs (started_at, cursor_before, status) \
         SELECT $1::float8 - 2 * 86400, 0, 'running' FROM generate_series(1, 3)",
        crate::episodes::now(),
    )
    .await;
    execute_at(
        &f.ready,
        "INSERT INTO retrieval_events (query_text, origin, served, created_at) \
         VALUES ('old', 'search', '[]', $1::float8 - 400 * 86400)",
        crate::episodes::now(),
    )
    .await;
    execute(
        &f.ready,
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused'; END $$; \
         CREATE TRIGGER refuse BEFORE DELETE ON dream_runs \
         FOR EACH STATEMENT EXECUTE FUNCTION refuse()",
    )
    .await;
    const RUNNING: &str = "SELECT count(*) FROM dream_runs WHERE status = 'running'";
    const FAILED: &str = "SELECT count(*) FROM dream_runs WHERE status = 'failed'";
    const OLD: &str = "SELECT count(*) FROM retrieval_events WHERE query_text = 'old'";
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    crate::background::Duties::sweep(f.svc.as_ref(), stopped)
        .await
        .unwrap_err();
    assert_eq!(count(&f.ready, RUNNING).await, 3);
    assert_eq!(count(&f.ready, FAILED).await, 0);
    assert_eq!(count(&f.ready, OLD).await, 1);

    execute(&f.ready, "DROP TRIGGER refuse ON dream_runs").await;
    sweep(&f).await;
    assert_eq!(count(&f.ready, RUNNING).await, 0);
    assert_eq!(count(&f.ready, FAILED).await, 1);
    assert_eq!(count(&f.ready, OLD).await, 0);
}

/// `config-live-surprise`: the next store answers to the patched surprise
/// threshold. The near restatement is placed at the similarity the
/// recording measured (surprise 0.0445); at the boot threshold 0 the same
/// store is admitted.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_surprise_threshold_follows_a_live_patch() {
    let f = open("config-live-surprise", QUIET).await;
    assert_eq!(f.svc.config.memory.surprise_threshold, 0.0);
    let sentence = "I have a Ragdoll cat named Jacque";
    let near = format!("{sentence}.");
    let out = call(&f.app, "memory_store", json!({"text": sentence})).await;
    assert_eq!(out["stored"], true, "fixture: {out}");
    let q = query_row(&f.ready, &near);

    place(&f.ready, &q, Some((sentence, 1.0 - 0.0445)));
    let out = call(&f.app, "memory_store", json!({"text": near})).await;
    assert_eq!(
        (&out["stored"], &out["surprise"]),
        (&json!(true), &json!(0.0445)),
        "at the boot threshold: {out}"
    );

    patch(&f, "memory.surprise_threshold", json!(0.99));
    place(&f.ready, &q, Some((sentence, 1.0 - 0.0445)));
    let out = call(&f.app, "memory_store", json!({"text": near})).await;
    assert_eq!(out["stored"], false, "{out}");
    assert_eq!(out["reason"], "below_surprise_threshold", "{out}");
    assert_eq!(out["surprise"], json!(0.0445), "{out}");
    assert_eq!(count(&f.ready, "SELECT count(*) FROM entries").await, 2);
}

/// `config-live-signal-retention`: the lessons pass of the next dream run
/// prunes outcome signals by the patched retention.
/// Clock margin: the lessons pass reads the real clock; the signal is seeded
/// 100 days old against 365 and 30 days, so only a clock step of more than
/// 70 days inside the test could change the result.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn signal_retention_follows_a_live_patch() {
    let f = open(
        "config-live-signal-retention",
        "memory:\n  graph_insight:\n    enabled: false\n  lessons:\n    infer_outcomes: false\n    signal_retention_days: 365\n  dream:\n    enabled: false\n    stall_notice: false\n",
    )
    .await;
    let m = &f.svc.config.memory;
    assert!(m.lessons_enabled && m.lessons_synthesize_in_dream);
    assert_eq!(m.lessons_signal_retention_days, 365);
    execute_at(
        &f.ready,
        "INSERT INTO outcome_signals (task, outcome, created_at, consumed_at) \
         VALUES ('old fixture task', 'success', $1::float8 - 100 * 86400, 1)",
        crate::episodes::now(),
    )
    .await;
    const OLD: &str = "SELECT count(*) FROM outcome_signals WHERE task = 'old fixture task'";
    let lessons = || async {
        crate::dream::lessons::synthesize_lessons(
            &f.svc,
            &f.svc.runtime_config().memory,
            &f.ready,
            &crate::episodes::Caller::default(),
            "fixture",
            &crate::dream::extractor::Extractor::NoOp,
        )
        .await
        .unwrap()
    };

    lessons().await;
    assert_eq!(
        count(&f.ready, OLD).await,
        1,
        "retention at its boot value 365"
    );
    patch(&f, "memory.lessons.signal_retention_days", json!(30));
    assert_eq!(
        count(&f.ready, OLD).await,
        1,
        "a patch alone prunes nothing"
    );
    lessons().await;
    assert_eq!(count(&f.ready, OLD).await, 0, "retention patched to 30");
}
