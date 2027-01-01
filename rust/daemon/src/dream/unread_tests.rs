//! Only a memory that a model read is marked as read (#2503): dreams without
//! a complete extractor, and answers that are not the asked JSON.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const HERON: &str = "A heron returned to the north pond near the bridge.";
const WEST: &str = "Alpha Server moved to the west region in 2025.";

/// A bank whose dreams use the loopback model and take every setting from
/// the configuration, none from the process environment.
async fn setup(answer: impl FnMut(&str) -> (u16, Value) + Send + 'static) -> Fixture {
    let (svc, ready) = fixture_service().await;
    let extractor = model_with(answer, json!({"lessons": []}));
    let mut cfg = (*svc.runtime_config()).clone();
    cfg.dream.enabled = true;
    cfg.dream.extractor_source = "config".into();
    cfg.dream.extractor_mode = "primary".into();
    cfg.dream.extractor_base_url = Some(extractor.as_compat().unwrap().base_url.clone());
    cfg.dream.extractor_model = Some("m".into());
    svc.publish_config(cfg);
    Fixture {
        svc,
        ready,
        extractor,
    }
}

fn change(f: &Fixture, change: impl FnOnce(&mut DreamConfig)) {
    let mut cfg = (*f.svc.runtime_config()).clone();
    change(&mut cfg.dream);
    f.svc.publish_config(cfg);
}

async fn run(f: &Fixture, trigger: Trigger) -> Value {
    run_auto(
        &f.svc,
        f.svc.runtime_config(),
        f.ready.clone(),
        caller(),
        "fixture".into(),
        None,
        trigger,
    )
    .await
    .unwrap()
}

async fn status(f: &Fixture) -> Value {
    crate::dream::service::status(&f.ready, &f.svc.runtime_config())
        .await
        .unwrap()
}

async fn health(f: &Fixture) -> Value {
    crate::health::payload(&f.svc, &crate::auth::PrincipalStore::new(), false).await
}

/// The same bank under a new daemon, with the same settings and model.
async fn restart(f: Fixture) -> Fixture {
    let cfg = f.svc.runtime_config();
    let extractor = f.extractor;
    drop((f.ready, f.svc));
    let (svc, ready) = super::super::fixture_service_with(|c| c.dream = cfg.dream.clone()).await;
    Fixture {
        svc,
        ready,
        extractor,
    }
}

fn fact() -> (u16, Value) {
    (200, json!({"claims": [says("Alpha Server", "north", 1)]}))
}

const PROSE: &str = "Sorry, I cannot help with that.";

fn prose() -> (u16, Value) {
    (200, json!(PROSE))
}

async fn waits(f: &Fixture, ids: &[i64]) {
    let waiting = f
        .rows("SELECT id::text FROM entries WHERE dream_state = 'pending' ORDER BY entries.id")
        .await;
    let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
    assert_eq!(waiting, ids);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_incomplete_extractor_takes_no_memory_and_a_save_recovers() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let f = setup(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        fact()
    })
    .await;
    let note = f.note(ALPHA).await;
    let good = f.svc.runtime_config();
    let url = good.dream.extractor_base_url.clone();
    let mut said = "configured";
    for (mode, primary, model, fallback, cause, step) in [
        (
            "primary",
            true,
            false,
            true,
            "missing_model",
            "Dreamer card",
        ),
        (
            "primary",
            true,
            false,
            false,
            "missing_model",
            "Dreamer card",
        ),
        ("auto", true, false, false, "missing_model", "Dreamer card"),
        (
            "primary",
            false,
            true,
            true,
            "missing_url",
            "`PSEUDOLIFE_DREAM_BASE_URL`",
        ),
        (
            "fallback",
            true,
            true,
            false,
            "missing_url",
            "`PSEUDOLIFE_DREAM_FALLBACK_BASE_URL`",
        ),
    ] {
        change(&f, |d| {
            d.extractor_mode = mode.into();
            d.extractor_base_url = url.clone().filter(|_| primary);
            d.extractor_model = model.then(|| "m".into());
            d.fallback_base_url = url.clone().filter(|_| fallback);
            d.fallback_model = fallback.then(|| "backup".into());
        });
        // Named before any dream met it.
        let line = status(&f).await["stall_line"].clone();
        assert!(line.as_str().unwrap().contains(step), "{mode}: {line}");
        let dream = f.svc.runtime_config().dream.clone();
        let check = crate::dream::extractor::check::check(&dream, false).await;
        assert_eq!(check["state"], "none", "{mode}");
        assert!(check["line"].as_str().unwrap().contains(step), "{check}");
        assert_eq!(health(&f).await["extractor"], said, "{mode}");
        said = "stalled";

        for trigger in [Trigger::Mcp, Trigger::SessionEnd] {
            let out = run(&f, trigger).await;
            assert_eq!(out["pulled"], 0, "{out}");
            assert!(out["error"].is_string(), "{out}");
        }
        waits(&f, &[note]).await;
        let (status, health) = (status(&f).await, health(&f).await);
        assert_eq!(status["backlog"], 1);
        assert_eq!(status["stall"]["cause"], cause, "{status}");
        assert_eq!(health["extractor"], "stalled", "{health}");
        for line in [&status["stall_line"], &health["stall"]["line"]] {
            assert!(line.as_str().unwrap().contains(step), "{line}");
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let old = f.svc.runtime_config();
    f.svc.publish_config((*good).clone());
    // A dream that began before the save ends after it.
    let late = run_auto(
        &f.svc,
        old,
        f.ready.clone(),
        caller(),
        "fixture".into(),
        None,
        Trigger::SessionEnd,
    );
    assert!(late.await.unwrap()["error"].is_string());
    let fixed = status(&f).await;
    assert!(fixed["stall"].is_null(), "{fixed}");
    assert!(fixed["stall_line"].is_null(), "{fixed}");
    assert_eq!(fixed["last_stall"]["recovered_by"], "settings");
    assert_eq!(run(&f, Trigger::Sweep).await["pulled"], 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
}

/// Running without an extractor is a choice (#2876): the memories wait and
/// the status says how to have them read, but nothing is called a failure.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn without_any_extractor_memories_wait_and_nothing_is_a_failure() {
    let f = setup(|_| fact()).await;
    let good = f.svc.runtime_config();
    change(&f, |d| {
        d.extractor_base_url = None;
        d.min_batch = 1;
    });
    let note = f.note(ALPHA).await;
    let signal = "INSERT INTO outcome_signals (task, outcome, detail, polarity, origin, \
                  created_at) VALUES ('old', 'success', 'long ago', '+', 'agent', 1)";
    crate::txn::with_client(f.ready.storage.client(), |c| c.batch_execute(signal))
        .await
        .unwrap();
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    crate::dream::ticks::sweep(&f.svc, &f.ready, &stopped)
        .await
        .unwrap();
    assert!(status(&f).await["last_run"].is_null(), "the sweep ran one");
    let out = run(&f, Trigger::SessionEnd).await;
    assert_eq!(out["pulled"], 0, "{out}");
    assert!(out["error"].is_string(), "{out}");
    waits(&f, &[note]).await;
    // The work that needs no model goes on.
    let signals = f.rows("SELECT count(*)::text FROM outcome_signals").await;
    assert_eq!(signals, ["0"]);
    // Due for longer than the overdue rule allows.
    f.ready
        .dream_run
        .stall
        .lock()
        .unwrap()
        .set_sweep_interval(0.001);
    change(&f, |d| d.sweep_interval_seconds = 0.001);
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let status = status(&f).await;
        assert_eq!(status["would_fire"], true, "{status}");
        assert!(status["stall"].is_null(), "{status}");
        let line = status["stall_line"].as_str().unwrap();
        assert!(line.contains("`PSEUDOLIFE_DREAM_BASE_URL`"), "{line}");
    }
    assert_eq!(health(&f).await["extractor"], "none");

    // An extractor that failed and was then removed is not reported for ever,
    // also where a dream that outlived the save records one more failure.
    let failed = json!({"extractor_failed": true, "extractor_error": {"cause": "timeout"}});
    let fail = || {
        let mut tracker = f.ready.dream_run.stall.lock().unwrap();
        for _ in 0..2 {
            tracker.record(failed.as_object().unwrap(), false, None, None);
        }
    };
    let none = f.svc.runtime_config();
    f.svc.publish_config((*good).clone());
    fail();
    assert_eq!(status(&f).await["stall"]["cause"], "timeout");
    f.svc.publish_config((*none).clone());
    assert!(status(&f).await["stall"].is_null());
    fail();
    crate::dream::ticks::sweep(&f.svc, &f.ready, &stopped)
        .await
        .unwrap();
    assert!(status(&f).await["stall"].is_null());
    f.svc.publish_config((*good).clone());
    assert_eq!(run(&f, Trigger::Sweep).await["pulled"], 1);
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
}

/// A memory waits because no model is set up, and somebody corrects what it
/// says. The model that is added later reads it, and the correction stays; a
/// memory saved after the correction still updates it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_memory_that_waited_for_a_model_changes_no_later_correction() {
    let f = setup(|_| fact()).await;
    let good = f.svc.runtime_config();
    change(&f, |d| d.extractor_base_url = None);
    let note = f.note(ALPHA).await;
    assert_eq!(run(&f, Trigger::SessionEnd).await["pulled"], 0);
    let mut correction = CortexWriteArgs::new("Alpha Server", "state", "south");
    // The two marks that `memory_fact_set` gives a write.
    correction.source = crate::stores::sources::Source::Hand;
    correction.deliberate = true;
    crate::fact_set::cortex_write(&f.svc, &f.ready, &caller(), "hand".into(), correction)
        .await
        .unwrap();
    let f = restart(f).await;
    waits(&f, &[note]).await;
    f.svc.publish_config((*good).clone());
    let out = run(&f, Trigger::Sweep).await;
    assert_eq!(
        (&out["pulled"], &out["older_note"]),
        (&json!(1), &json!(1)),
        "{out}"
    );
    waits(&f, &[]).await;
    assert_eq!(f.facts().await, ["Alpha Server|south"]);
    f.note("Alpha Server went back to the north region this morning.")
        .await;
    assert_eq!(run(&f, Trigger::Sweep).await["pulled"], 1);
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unreadable_answer_pauses_and_only_an_honest_nothing_is_read() {
    let refusal = json!({"choices": [{"message": {"content": null, "refusal": "no"}}]});
    let mut answers = vec![
        json!("  "),
        json!(PROSE),
        refusal,
        json!({"verdicts": []}),
        json!({"claims": [{"subject": "Alpha Server", "object": "north"}]}),
    ]
    .into_iter();
    let f = setup(move |_| {
        let answer = answers.next();
        (200, answer.unwrap_or_else(|| json!({"claims": []})))
    })
    .await;
    let note = f.note(ALPHA).await;
    // More failures than set a memory aside.
    for _ in 0..5 {
        let out = run(&f, Trigger::Mcp).await;
        assert_eq!(out["hold_phase"], "extract", "{out}");
        assert_eq!(out["extractor_error"]["cause"], "bad_output", "{out}");
        assert!(out["retry_at"].is_f64(), "{out}");
        let paused = run(&f, Trigger::Sweep).await;
        assert_eq!(paused["skipped"], "extractor_backoff", "{paused}");
        waits(&f, &[note]).await;
    }
    let status = status(&f).await;
    let line = status["stall_line"].as_str().unwrap();
    assert!(line.contains("use a model that follows JSON"), "{line}");
    assert!(line.contains("next automatic attempt"), "{line}");
    let read = run(&f, Trigger::Mcp).await;
    assert_eq!(read["pulled"], 1, "{read}");
    assert_eq!(read["claims"], 0);
    assert_eq!(read["quarantined"], 0);
    waits(&f, &[]).await;
}

/// One bad memory after a service that worked is set aside and named. What
/// the service did before a settings change or a restart does not count.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_lone_bad_memory_is_set_aside_only_by_a_service_seen_working() {
    let f = setup(|body| match body.contains("omatoes") {
        true => prose(),
        false => (200, json!({"claims": []})),
    })
    .await;
    f.note(ALPHA).await;
    assert_eq!(run(&f, Trigger::Sweep).await["pulled"], 1);
    let bad = f.note(BETA).await;
    for _ in 0..2 {
        assert_eq!(run(&f, Trigger::Sweep).await["hold_phase"], "extract");
    }
    let out = run(&f, Trigger::Sweep).await;
    assert_eq!(out["quarantined_ids"], json!([bad]), "{out}");

    let next = f.note("Cherry tomatoes grew after the rain.").await;
    let good = f.svc.runtime_config();
    change(&f, |d| d.extractor_model = Some("another".into()));
    f.svc.publish_config((*good).clone());
    for _ in 0..4 {
        let out = run(&f, Trigger::Mcp).await;
        assert!(out["retry_at"].is_f64(), "changed and changed back: {out}");
    }
    f.note(HERON).await;
    for _ in 0..2 {
        assert_eq!(run(&f, Trigger::Mcp).await["hold_phase"], "extract");
    }
    let out = run(&f, Trigger::Mcp).await;
    assert_eq!(out["quarantined_ids"], json!([next]), "{out}");

    let last = f.note("The last tomatoes were picked in May.").await;
    let f = restart(f).await;
    for _ in 0..4 {
        let out = run(&f, Trigger::Mcp).await;
        assert!(out["retry_at"].is_f64(), "restarted: {out}");
    }
    waits(&f, &[last]).await;
    // A newer one shows that the service works, so it is read soon.
    f.note(WEST).await;
    f.ready.dream_run.wait(3600);
    for _ in 0..2 {
        let out = run(&f, Trigger::Sweep).await;
        assert_eq!(out["hold_phase"], "extract");
        assert!(out.get("retry_at").is_none(), "the pause is over: {out}");
    }
    let out = run(&f, Trigger::Sweep).await;
    assert_eq!(out["quarantined_ids"], json!([last]), "{out}");
    waits(&f, &[]).await;
}

/// The extraction calls of two hours with a sweep every 10 minutes and a
/// session that ends 5 minutes after each.
async fn calls_by_hour(f: &Fixture, calls: &AtomicUsize) -> Vec<usize> {
    let mut by_hour = Vec::new();
    for _ in 0..2 {
        for minute in 0..60 {
            match minute % 10 {
                0 => drop(run(f, Trigger::Sweep).await),
                5 => drop(run(f, Trigger::SessionEnd).await),
                _ => {}
            }
            f.ready.dream_run.wait(60);
        }
        by_hour.push(calls.swap(0, Ordering::SeqCst));
    }
    by_hour
}

/// A model that only writes prose costs one call an attempt, however many
/// memories wait. Until #2503 each one that came alone cost 3 calls and was
/// then marked as read; forty at once cost 412 calls in the first hour and
/// 492 in the next.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_model_that_never_answers_is_asked_less_and_less() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let mut f = setup(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        prose()
    })
    .await;
    let mut ids = vec![f.note(BETA).await];
    for notes in [1, 40] {
        for n in ids.len()..notes {
            let text = format!("Test garden report number {n} recorded a different plant.");
            ids.push(f.note(&text).await);
        }
        f = restart(f).await;
        assert_eq!(calls_by_hour(&f, &calls).await, [3, 1], "{notes}");
        // From a model on this computer to one behind a key.
        change(&f, |d| d.extractor_api_key = Some("fixture-key".into()));
        assert_eq!(calls_by_hour(&f, &calls).await, [3, 1], "{notes}");
        // Memories that come in later add no calls.
        let text = format!("The {notes} reports were filed in the green binder.");
        ids.push(f.note(&text).await);
        assert_eq!(calls_by_hour(&f, &calls).await, [1, 1], "{notes}");
        waits(&f, &ids).await;
        change(&f, |d| d.extractor_api_key = None);
    }
}
