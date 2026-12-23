//! When the dream status asks for a person (#1517): a queue that waits, with
//! or without votes, and a judge that keeps failing.

use serde_json::{Value, json};
use tokio_postgres::Client;

use super::{ReviewQueue, review_queue_health};
use crate::config::{Config, DeepDreamConfig};

fn config(edit: impl FnOnce(&mut DeepDreamConfig)) -> DeepDreamConfig {
    let mut cfg = DeepDreamConfig::default();
    edit(&mut cfg);
    let modes = [
        ("judge_mode", cfg.judge_mode.clone()),
        ("link_judge_mode", cfg.link_judge_mode.clone()),
        ("junk_judge_mode", cfg.junk_judge_mode.clone()),
    ];
    for (key, mode) in modes {
        cfg.as_dict.insert(key.into(), json!(mode));
    }
    cfg
}

fn applying() -> DeepDreamConfig {
    config(|c| {
        c.judges_enabled = true;
        c.judge_mode = "auto-reject".into();
        c.link_judge_mode = "auto".into();
        c.junk_judge_mode = "auto".into();
    })
}

fn queue(name: &'static str, pending: i64, oldest: f64, unjudged: Option<f64>) -> ReviewQueue {
    ReviewQueue {
        name,
        pending,
        oldest_days: Some(oldest),
        unjudged_days: unjudged,
    }
}

#[test]
fn a_voted_proposal_that_waits_is_a_reason_in_every_queue() {
    for name in ["merge", "link", "junk"] {
        assert_eq!(
            queue(name, 324, 71.0, None).reasons(&applying()),
            [format!(
                "oldest pending {name} proposal 71 days old (324 pending): the {name} judge has \
                 voted on it, and it still waits"
            )]
        );
    }
}

/// `attention.voted`: the queues whose judge did its part. One that does not
/// apply verdicts, or never voted on a late proposal, did not.
#[test]
fn a_queue_counts_as_voted_only_when_its_judge_voted_on_what_is_late() {
    let shadow = config(|c| c.judges_enabled = true);
    for name in ["merge", "link", "junk"] {
        for (oldest, unjudged, voted) in [
            (71.0, None, true),
            (71.0, Some(2.0), true),
            (71.0, Some(20.0), false),
            (2.0, Some(2.0), false),
            (2.0, None, true),
        ] {
            let q = queue(name, 900, oldest, unjudged);
            assert_eq!(q.voted(&applying()), voted, "{name} {oldest} {unjudged:?}");
            assert!(!q.voted(&shadow), "{name}");
        }
    }
}

#[test]
fn an_unjudged_proposal_still_names_the_judge_that_does_not_run() {
    assert_eq!(
        queue("merge", 324, 71.0, Some(20.0)).reasons(&applying()),
        [
            "oldest unjudged merge proposal 20 days old (324 pending) while the merge judge is \
             auto-reject"
        ]
    );
    let shadow = config(|c| c.judges_enabled = true);
    assert_eq!(
        queue("link", 100, 14.0, Some(14.0)).reasons(&shadow),
        [
            "oldest pending link proposal 14 days old (100 pending) while the link judge is \
             shadow"
        ]
    );
}

/// The near misses: few proposals however old, many fresh ones under the
/// count, and both rules turned off.
#[test]
fn a_short_or_a_fresh_queue_asks_for_nobody() {
    let cfg = applying();
    for name in ["merge", "link", "junk"] {
        assert!(queue(name, 99, 400.0, Some(400.0)).reasons(&cfg).is_empty());
        assert!(queue(name, 499, 13.9, Some(13.9)).reasons(&cfg).is_empty());
        assert_eq!(
            queue(name, 500, 0.1, None).reasons(&cfg),
            [format!("500 {name} proposals pending (alert at 500)")]
        );
        let off = config(|c| {
            c.review_queue_alert_pending = 0;
            c.review_queue_alert_age_days = 0.0;
        });
        assert!(queue(name, 9000, 400.0, None).reasons(&off).is_empty());
    }
}

async fn fill(c: &Client, sql: &str) {
    crate::txn::run(c, |c| async move { c.batch_execute(sql).await })
        .await
        .unwrap_or_else(|e| panic!("fixture: {sql}: {e}"));
}

/// Through PostgreSQL and the sweep: judged merges that wait, then links
/// alone, then a judge whose endpoint is dead for three sweeps.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_status_names_waiting_queues_and_failing_judges() {
    let tweak = |config: &mut Config| {
        config.memory.deep_dream = DeepDreamConfig {
            auto_tick: false,
            analyzer_file_duplicates: false,
            // Nothing listens there: every judge call is refused at once.
            judge_url: Some("http://127.0.0.1:9/v1".into()),
            judge_model: Some("fixture-judge".into()),
            ..applying()
        };
    };
    let (svc, ready) = crate::dream::run::preimage_tests::fixture_service_with(tweak).await;
    let c = ready.storage.client();
    let now = crate::episodes::now();
    let block = || async { review_queue_health(&ready, &svc.config, now, false).await };

    let quiet = block().await;
    assert_eq!(
        quiet["attention"],
        json!({"needed": false, "reasons": [], "queues": [], "voted": []}),
        "{quiet}"
    );
    assert_eq!(quiet["judge_failures"], json!({}));

    fill(
        c,
        "INSERT INTO entities (canonical, display, created_at) \
         SELECT 'node-' || n, 'Node ' || n, 1 FROM generate_series(1, 260) n; \
         INSERT INTO entity_proposals (kind, entity_id, into_id, score, reason, created_at, \
         judge_verdict, judge_confidence, judge_model) \
         SELECT 'merge', a.id, b.id, 0.7, 'fixture', extract(epoch FROM now()) - 71 * 86400, \
         'leave', 0.5, 'fixture-judge' \
         FROM entities a JOIN entities b ON b.id = a.id + 130 WHERE a.id <= \
         (SELECT min(id) + 119 FROM entities)",
    )
    .await;
    let merges = block().await;
    assert_eq!(merges["pending"]["merge"], json!(120), "{merges}");
    assert_eq!(merges["attention"]["queues"], json!(["merge"]), "{merges}");
    assert_eq!(merges["attention"]["voted"], json!(["merge"]), "{merges}");
    assert_eq!(merges["oldest_unjudged_merge_age_days"], Value::Null);
    assert_eq!(merges["oldest_merge_age_days"], json!(71.0));

    fill(
        c,
        "DELETE FROM entity_proposals; \
         INSERT INTO edge_proposals (src_id, relation, dst_id, confidence, source, created_at) \
         SELECT a.id, 'uses', b.id, 0.6, 'deep-dream', extract(epoch FROM now()) - 40 * 86400 \
         FROM entities a JOIN entities b ON b.id = a.id + 130 WHERE a.id <= \
         (SELECT min(id) + 119 FROM entities)",
    )
    .await;
    let links = block().await;
    assert_eq!(links["attention"]["queues"], json!(["link"]), "{links}");
    assert_eq!(links["attention"]["voted"], json!([]), "{links}");
    assert_eq!(links["oldest_link_age_days"], json!(40.0));
    assert_eq!(
        links["attention"]["reasons"],
        json!([
            "oldest unjudged link proposal 40 days old (120 pending) while the link judge is auto"
        ])
    );

    let (_stop, rx) = tokio::sync::watch::channel(false);
    for sweep in 1..=3u32 {
        crate::dream::ticks::sweep(&svc, &ready, &rx).await.unwrap();
        let now = block().await;
        assert_eq!(
            now["judge_failures"]["link"]["consecutive"],
            json!(sweep),
            "{now}"
        );
        let reasons = now["attention"]["reasons"].to_string();
        assert_eq!(
            reasons.contains("the link judge has failed 3 sweeps in a row"),
            sweep == 3,
            "sweep {sweep}: {reasons}"
        );
    }
    let failing = block().await;
    // The merge queue is empty, so its judge had nothing to fail at.
    assert!(
        failing["judge_failures"].get("merge").is_none(),
        "{failing}"
    );
}
