//! The automatic work and safety checks from #2547. A tick here is one
//! invocation of the service duty, with no timer or background loop.

use std::fs;

use super::{Endpoint, Fixture, count, execute, json, note, open, quiet, save, status, tick};
use crate::dream::deep::deep;
use serde_json::Value;

/// An agent link that the deep dream will rescore and retire. The two
/// gateway names can be proposed for review by the analyzer.
async fn graph(label: &str, settings: &str) -> Fixture {
    let f = open(
        label,
        &format!(
            "memory:
  lessons:
    enabled: false
  dream:
    enabled: true
    stall_notice: false
    extractor_source: config
  deep_dream:
    judge_mode: 'off'
    link_judge_mode: 'off'
    junk_judge_mode: 'off'
    curation_judge_mode: 'off'
    candidate_judge_mode: 'off'
{settings}"
        ),
    )
    .await;
    execute(
        &f.ready,
        "INSERT INTO entities (canonical, display, created_at) VALUES
            ('llama-server', 'llama-server', 1), ('postgres', 'postgres', 1),
            ('billing-gateway', 'Billing Gateway', 1),
            ('billing-gateway-service', 'Billing Gateway Service', 1);
         INSERT INTO edges (src_id, relation, dst_id, confidence, origin, asserted_at)
            SELECT a.id, 'runs-on', b.id, 0.9, 'agent', 1 FROM entities a, entities b
            WHERE a.canonical = 'llama-server' AND b.canonical = 'postgres'",
    )
    .await;
    f
}

const LIVE: &str =
    "SELECT count(*) FROM edges WHERE relation = 'runs-on' AND superseded_at IS NULL";
const STAMP: &str = "SELECT count(*) FROM meta WHERE key = 'deep_last_apply'";
const FILED: &str = "SELECT count(*) FROM entity_proposals p
    JOIN entities a ON a.id = p.entity_id JOIN entities b ON b.id = p.into_id
    WHERE p.kind = 'merge' AND p.status = 'pending' AND p.reason LIKE 'analyzer-duplicate%'
    AND a.canonical LIKE 'billing-gateway%' AND b.canonical LIKE 'billing-gateway%'";

fn check_snapshot(path: &std::path::Path) {
    let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let edges = saved["edges"].as_array().unwrap();
    let edge = edges.iter().find(|e| e["relation"] == "runs-on").unwrap();
    assert!(edge.get("superseded_at").unwrap().is_null());
    assert!(edge["confidence"].as_f64().unwrap() > 0.8);
}

/// `dream-deep-snapshot-failed`: no rescore, retirement or watermark
/// before the safety copy succeeds. The same graph can then be retried.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_failed_snapshot_leaves_the_graph_untouched_and_due() {
    let f = graph("snapshot-refusal", "    analyzer_file_duplicates: false").await;
    let dir = f.svc.data_dir.join("graph_snapshots");
    fs::write(&dir, b"occupied").unwrap();
    let out = deep(&f.svc, &f.ready, true, false).await.unwrap();
    assert_eq!(out["error"], "snapshot_failed", "{out}");
    assert_eq!(out["applied"], false);
    assert_eq!(count(&f.ready, LIVE).await, 1);
    assert_eq!(count(&f.ready, STAMP).await, 0);
    assert_eq!(status(&f).await["deep_dream"]["recommended"], true);

    fs::remove_file(&dir).unwrap();
    let retry = deep(&f.svc, &f.ready, true, false).await.unwrap();
    assert_eq!(retry["applied"], true, "{retry}");
    check_snapshot(&dir.join(retry["snapshot"].as_str().unwrap()));
    assert_eq!(count(&f.ready, LIVE).await, 0);
    assert_eq!(count(&f.ready, STAMP).await, 1);
}

/// `dream-deep-apply-cautious`: scoring and the safety copy still run
/// when automatic removal and analyzer filing have been switched off.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_cautious_apply_keeps_the_link_and_files_no_analyzer_pair() {
    let f = graph(
        "cautious",
        "    auto_apply_safe: false\n    analyzer_file_duplicates: false",
    )
    .await;
    let plan = deep(&f.svc, &f.ready, false, false).await.unwrap();
    assert_eq!(plan["would_supersede"].as_array().unwrap().len(), 1);
    let out = deep(&f.svc, &f.ready, true, false).await.unwrap();
    assert_eq!(out["applied"], true, "{out}");
    assert_eq!(out["rescored"], 1);
    assert_eq!(out["superseded"], 0);
    assert_eq!(out["analyzer_filed"], 0);
    assert_eq!(count(&f.ready, LIVE).await, 1);
    let rescored =
        "SELECT count(*) FROM edges WHERE relation = 'runs-on' AND confidence < 0.9::real";
    assert_eq!(count(&f.ready, rescored).await, 1);
    assert_eq!(count(&f.ready, FILED).await, 0);
    assert_eq!(count(&f.ready, STAMP).await, 1);
    let dir = f.svc.data_dir.join("graph_snapshots");
    check_snapshot(&dir.join(out["snapshot"].as_str().unwrap()));
}

/// `sweep-deep-tick`: the next tick sees the watermark and does no
/// further work, even when the two ticks fall in the same clock second.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_sweep_snapshots_and_applies_a_due_deep_dream_once() {
    let f = graph(
        "deep-tick",
        "    auto_tick: true\n    analyzer_file_duplicates: false",
    )
    .await;
    assert_eq!(status(&f).await["deep_dream"]["recommended"], true);
    tick(&f).await;
    assert_eq!(count(&f.ready, LIVE).await, 0);
    assert_eq!(count(&f.ready, STAMP).await, 1);
    let dir = f.svc.data_dir.join("graph_snapshots");
    let mut files = fs::read_dir(&dir).unwrap();
    let first = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    check_snapshot(&first);
    fs::rename(first, f.svc.data_dir.join("first.json")).unwrap();
    assert_eq!(status(&f).await["deep_dream"]["recommended"], false);
    tick(&f).await;
    assert!(fs::read_dir(dir).unwrap().next().is_none());
}

/// `sweep-analyzer-tick`: a new pair waits once, decided links and
/// merges stay closed, and a pending link is left to its reviewer.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_sweep_files_lookalikes_and_closes_only_decided_pairs() {
    let f = graph(
        "analyzer-tick",
        "    auto_tick: false\n    analyzer_file_duplicates: true\n    judge_batch: 50",
    )
    .await;
    execute(
        &f.ready,
        "INSERT INTO edge_proposals
            (src_id, relation, dst_id, confidence, source, status, created_at)
         SELECT a.id, 'related-to', b.id, 0.5, 'analyzer',
                CASE WHEN b.canonical = 'postgres' THEN 'rejected' ELSE 'pending' END, 10
         FROM entities a, entities b WHERE a.canonical = 'llama-server'
            AND b.canonical IN ('postgres', 'billing-gateway');
         INSERT INTO entity_proposals (kind, entity_id, into_id, reason, status, created_at)
         SELECT 'merge', a.id, b.id, 'analyzer-duplicate: fixture', 'rejected', 20
         FROM entities a, entities b WHERE a.canonical = 'postgres'
            AND b.canonical = 'billing-gateway-service'",
    )
    .await;
    for _ in 0..2 {
        tick(&f).await;
        assert_eq!(count(&f.ready, FILED).await, 1);
        let closed = "SELECT count(*) FROM dismissed_pairs WHERE (a_norm, b_norm) IN
            (('llama-server', 'postgres'), ('billing-gateway-service', 'postgres'))";
        assert_eq!(count(&f.ready, closed).await, 2);
        assert_eq!(
            count(&f.ready, "SELECT count(*) FROM dismissed_pairs").await,
            2
        );
        let pending = "SELECT count(*) FROM edge_proposals p
                       JOIN entities a ON a.id = p.src_id JOIN entities b ON b.id = p.dst_id
                       WHERE p.status = 'pending' AND a.canonical = 'llama-server'
                       AND b.canonical = 'billing-gateway'";
        assert_eq!(count(&f.ready, pending).await, 1);
        let cursor = "SELECT count(*) FROM meta WHERE key = 'analyzer_duplicate_cursor'
                      AND (value->>'entity_id')::bigint = (SELECT max(id) FROM entities)";
        assert_eq!(count(&f.ready, cursor).await, 1);
        let reconciled = "SELECT count(*) FROM meta m
                          JOIN edge_proposals p ON p.id = (m.value->>'id')::bigint
                          WHERE m.key = 'analyzer_pair_reconcile_cursor'
                          AND (m.value->>'at')::float8 = 10
                          AND p.source = 'analyzer' AND p.status = 'rejected'";
        assert_eq!(count(&f.ready, reconciled).await, 1);
    }
}

/// `sweep-dream-auto`: reaching the batch size commits the pending
/// notes and advances the cursor without an explicit dream request.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_sweep_commits_a_full_batch_and_moves_the_cursor() {
    let endpoint = Endpoint::start();
    let f = quiet(
        "automatic-batch",
        &endpoint,
        "    min_batch: 3
    idle_seconds: 1000000000
  deep_dream:
    auto_tick: false
    judges_enabled: false",
    )
    .await;
    save(&f, &json!({"memory.dream.enabled": true}));
    endpoint.reply(
        "claims",
        json!({"claims": [{"entity": "tunnel", "attribute": "port", "value": "4003",
                           "confidence": 0.9, "source": 3}]}),
    );
    let runs = "SELECT count(*) FROM dream_runs WHERE status = 'committed'";
    note(&f, "The relay listens on port 4001.").await;
    note(&f, "The bridge listens on port 4002.").await;
    tick(&f).await;
    assert!(endpoint.kinds().is_empty());
    assert_eq!(count(&f.ready, runs).await, 0);
    note(&f, "The tunnel listens on port 4003.").await;
    tick(&f).await;
    assert_eq!(endpoint.kinds(), ["claims"]);
    assert_eq!(count(&f.ready, runs).await, 1);
    let acknowledged = "SELECT count(*) FROM entries WHERE dream_state = 'acknowledged'";
    assert_eq!(count(&f.ready, acknowledged).await, 3);
    let cursor = "SELECT count(*) FROM dream_runs
                  WHERE cursor_after = (SELECT value::text::float8 FROM meta
                                         WHERE key = 'cortex_dream_cursor')
                  AND pulled = 3 AND status = 'committed'
                  AND cursor_after = (SELECT max(ts) FROM entries)";
    assert_eq!(count(&f.ready, cursor).await, 1);
    assert_eq!(status(&f).await["backlog"], 0);
    let fact = "SELECT count(*) FROM facts WHERE entity_norm = 'tunnel' AND attribute_norm = 'port'
                AND value = '4003' AND status = 'current'";
    assert_eq!(count(&f.ready, fact).await, 1);
}

/// `health-tracking-error`: a broken acknowledgement secret prevents
/// dreaming but does not make the bank unavailable.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn health_names_a_tracking_failure_without_degrading_the_bank() {
    let f = open(
        "tracking-error",
        "memory:\n  dream:\n    extractor_source: config",
    )
    .await;
    execute(
        &f.ready,
        "INSERT INTO meta (key, value) VALUES ('dream_ack_secret_v1', '\"invalid\"')
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )
    .await;
    let code = "dream_ack_initialization_failed";
    assert_eq!(status(&f).await["error"], code);
    let health = crate::health::payload(&f.svc, &f.app.store, false).await;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["dream_tracking_error"], code);
}
