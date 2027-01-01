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
fn a_judged_proposal_that_waits_is_a_reason_in_every_queue() {
    for name in ["merge", "link", "junk"] {
        assert_eq!(
            queue(name, 324, 71.0, None).reasons(&applying()),
            [format!(
                "oldest pending {name} proposal 71 days old (324 pending): the {name} judge has \
                 seen it, and it still waits"
            )]
        );
    }
}

/// `attention.seen`: the queues whose judge did its part. One that does not
/// apply verdicts, or never came to a late proposal, did not.
#[test]
fn a_queue_counts_as_seen_only_when_its_judge_saw_what_is_late() {
    let shadow = config(|c| c.judges_enabled = true);
    for name in ["merge", "link", "junk"] {
        for (oldest, unjudged, seen) in [
            (71.0, None, true),
            (71.0, Some(2.0), true),
            (71.0, Some(20.0), false),
            (2.0, Some(2.0), false),
            (2.0, None, true),
        ] {
            let q = queue(name, 900, oldest, unjudged);
            assert_eq!(q.seen(&applying()), seen, "{name} {oldest} {unjudged:?}");
            assert!(!q.seen(&shadow), "{name}");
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

/// Listen on `socket` and answer every request with a refusal that repeats a
/// key: as it is, in an encoded address, and in the body.
fn repeat_a_key(socket: tokio::net::TcpSocket) {
    let listener = socket.listen(16).unwrap().into_std().unwrap();
    listener.set_nonblocking(false).unwrap();
    serve(listener, |_| {
        "HTTP/1.1 401 no otter7 at http://ott%65r7.example/\r\n\
         Content-Length: 6\r\nConnection: close\r\n\r\notter7"
            .into()
    });
}

/// Answer each request with what `reply` makes of its body.
fn serve(listener: std::net::TcpListener, mut reply: impl FnMut(&str) -> String + Send + 'static) {
    use std::io::{Read, Write};
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { return };
            // The whole request first: a close with bytes unread would reset
            // the connection.
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 65536]);
            loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse().unwrap_or(0));
                    body.len() >= length
                });
                if whole || n == 0 {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&buf);
            let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
            let _ = s.write_all(reply(body).as_bytes());
        }
    });
}

/// Through PostgreSQL and the sweep: judged merges that wait, then links
/// alone, then a judge whose endpoint is dead for three sweeps and refuses
/// it once the pause is over.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_status_names_waiting_queues_and_failing_judges() {
    // Bound and not listening: nobody else can take the port before the
    // fourth sweep, and Linux and Windows, where this runs, refuse a call to
    // it. (macOS would drop the call, and the sweeps would wait.)
    let silent = tokio::net::TcpSocket::new_v4().unwrap();
    silent.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = silent.local_addr().unwrap().port();
    let tweak = |config: &mut Config| {
        config.deep_dream = DeepDreamConfig {
            auto_tick: false,
            analyzer_file_duplicates: false,
            // Nothing listens there during the first sweeps: every judge call
            // is refused at once.
            judge_url: Some(format!("http://127.0.0.1:{port}/v1")),
            judge_model: Some("fixture-judge".into()),
            ..applying()
        };
    };
    let (svc, ready) = crate::dream::run::preimage_tests::fixture_service_with(tweak).await;
    let c = ready.storage.client();
    let now = crate::episodes::now();
    let block = || async { review_queue_health(&ready, &svc.runtime_config(), now, false).await };

    let quiet = block().await;
    assert_eq!(
        quiet["attention"],
        json!({"needed": false, "reasons": [], "queues": [], "seen": []}),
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
    assert_eq!(merges["attention"]["seen"], json!(["merge"]), "{merges}");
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
    assert_eq!(links["attention"]["seen"], json!([]), "{links}");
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
        assert_eq!(
            reasons.contains(". The sweeps leave the call that fails out until "),
            sweep == 3,
            "sweep {sweep}: {reasons}"
        );
    }
    let failing = block().await;
    // Two sweep intervals, and the next sweep does not ask.
    let until = failing["judge_failures"]["link"]["retry_at"].as_f64();
    let left = until.unwrap() - crate::episodes::now();
    assert!((1190.0..=1200.0).contains(&left), "{failing}");
    assert_eq!(
        failing["judge_failures"]["link"]["last_error"], "connection refused",
        "{failing}"
    );
    // The merge queue is empty, so its judge had nothing to fail at.
    assert!(
        failing["judge_failures"].get("merge").is_none(),
        "{failing}"
    );

    // An endpoint that answers: its status is said, none of its words are.
    repeat_a_key(silent);
    crate::dream::ticks::sweep(&svc, &ready, &rx).await.unwrap();
    let waiting = block().await;
    let link = &waiting["judge_failures"]["link"];
    assert_eq!(link["consecutive"], json!(3), "{waiting}");
    assert_eq!(link["last_error"], "connection refused", "{waiting}");
    ready.dream_run.judge_failures.wait(1200);
    crate::dream::ticks::sweep(&svc, &ready, &rx).await.unwrap();
    let refused = block().await;
    let link = &refused["judge_failures"]["link"];
    assert_eq!(link["consecutive"], json!(4), "{refused}");
    assert_eq!(link["last_error"], "HTTP Error 401", "{refused}");
    let all = refused.to_string().to_lowercase();
    assert!(!all.contains("otter") && !all.contains("%65"), "{refused}");

    // Dreaming switched off while the daemon runs: no sweep comes that could
    // end the count, and a judge that does not run is not failing.
    let mut off = svc.runtime_config().as_ref().clone();
    off.dream.enabled = false;
    let off = review_queue_health(&ready, &off, now, false).await;
    assert_eq!(off["judge_failures"], json!({}), "{off}");
    let reasons = off["attention"]["reasons"].to_string();
    assert!(!reasons.contains("has failed"), "{off}");
    assert_eq!(off["attention"]["queues"], json!(["link"]), "{off}");
}

/// Two judges on one endpoint, which answers one of them: that one is asked
/// in every sweep while the other waits (#2610). In the third sweep it takes
/// two seconds, which the pause of the other does not lose.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_judge_that_works_is_asked_while_another_waits() {
    use crate::dream::prompts::{JUNK_JUDGE_SYSTEM_PROMPT, LINK_JUDGE_SYSTEM_PROMPT};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = calls.clone();
    let mut junk_calls = 0;
    serve(listener, move |body| {
        let body: Value = serde_json::from_str(body).unwrap_or_default();
        let (status, answer) = match body["messages"][0]["content"].as_str() {
            Some(LINK_JUDGE_SYSTEM_PROMPT) => {
                log.lock().unwrap().push("link");
                (500, json!({"error": "down"}))
            }
            Some(JUNK_JUDGE_SYSTEM_PROMPT) => {
                log.lock().unwrap().push("junk");
                junk_calls += 1;
                if junk_calls == 3 {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                let keep = json!({"verdicts": [{"id": 1, "verdict": "keep", "confidence": 0.5}]});
                let said = json!({"message": {"content": keep.to_string()}});
                (200, json!({"model": "fixture-judge", "choices": [said]}))
            }
            _ => (404, json!({})),
        };
        let answer = answer.to_string();
        format!(
            "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        )
    });
    let tweak = |config: &mut Config| {
        config.deep_dream = DeepDreamConfig {
            auto_tick: false,
            analyzer_file_duplicates: false,
            judge_url: Some(url.clone()),
            judge_model: Some("fixture-judge".into()),
            ..applying()
        };
    };
    let (svc, ready) = crate::dream::run::preimage_tests::fixture_service_with(tweak).await;
    let c = ready.storage.client();
    fill(
        c,
        "INSERT INTO entities (canonical, display, created_at) \
         SELECT 'node-' || n, 'Node ' || n, 1 FROM generate_series(1, 10) n; \
         INSERT INTO edge_proposals (src_id, relation, dst_id, confidence, source, created_at) \
         SELECT min(id), 'uses', max(id), 0.6, 'deep-dream', 1 FROM entities",
    )
    .await;
    let (_stop, rx) = tokio::sync::watch::channel(false);
    for sweep in 1..=6 {
        fill(
            c,
            &format!(
                "INSERT INTO entity_proposals (kind, entity_id, score, reason, created_at) \
                 SELECT 'junk', id, 0.9, 'fixture', 1 FROM entities WHERE canonical = 'node-{}'",
                sweep + 1
            ),
        )
        .await;
        // The sixth sweep comes after the pause.
        if sweep == 6 {
            ready.dream_run.judge_failures.wait(1200);
        }
        crate::dream::ticks::sweep(&svc, &ready, &rx).await.unwrap();
        let asked = std::mem::take(&mut *calls.lock().unwrap());
        let want = match sweep {
            4 | 5 => vec!["junk"],
            _ => vec!["link", "junk"],
        };
        assert_eq!(asked, want, "sweep {sweep}");
        if sweep == 3 {
            let failures = &ready.dream_run.judge_failures;
            let (_, link) = failures.failing(&svc.runtime_config()).remove(0);
            let left = link.retry_at.unwrap() - crate::episodes::now();
            assert!((1199.0..=1200.0).contains(&left), "{left}");
        }
    }
}
