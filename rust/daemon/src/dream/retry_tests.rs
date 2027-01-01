//! Failed claims passes on a disposable bank. The loopback fixture counts
//! only claims requests, independently of post-commit stages.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn recovered() -> Value {
    json!({"claims": [says("Alpha Server", "north", 1)]})
}

async fn with_replies(reply: impl FnMut(&str) -> (u16, Value) + Send + 'static) -> Fixture {
    let (svc, ready) = fixture_service().await;
    Fixture {
        svc,
        ready,
        extractor: model_with(reply, json!({"lessons": []})),
    }
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_lone_note_waits_for_the_model_and_then_yields_its_fact() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let f = with_replies(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) < 4 {
            (
                404,
                json!({"error": {"code": "model_not_found", "message": "unknown model m"}}),
            )
        } else {
            (200, recovered())
        }
    })
    .await;
    f.note(ALPHA).await;
    let before = f.ready.cortex.snapshot().dream_cursor;
    for attempt in 1..=4 {
        let out = f.dream().await;
        assert_eq!(out.get("hold_phase"), Some(&json!("extract")), "{out:?}");
        assert_eq!(out["extractor_error"]["cause"], "model_not_served");
        assert_eq!(calls.load(Ordering::SeqCst), attempt);
        assert_eq!(f.ready.cortex.snapshot().dream_cursor, before);
    }
    let out = f.dream().await;
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
    done(&f, &out).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unreadable_answer_names_the_note_and_the_next_one_is_read() {
    let f = with_replies(|body| {
        if body.contains("Tomatoes") {
            (200, json!("not valid JSON"))
        } else {
            (200, recovered())
        }
    })
    .await;
    f.note("Alpha Server moved to the west region in 2025.")
        .await;
    assert_eq!(f.dream().await["pulled"], 1);
    let bad = f.note(BETA).await;
    for _ in 0..2 {
        let out = f.dream().await;
        assert_eq!(out["hold_phase"], "extract");
        assert!(!out.contains_key("retry_at"), "the service works: {out:?}");
    }
    let out = f.dream().await;
    assert_eq!(out.get("quarantined"), Some(&json!(1)), "{out:?}");
    assert_eq!(out.get("quarantined_ids"), Some(&json!([bad])));
    f.note(ALPHA).await;
    let next = f.dream().await;
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
    done(&f, &next).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn all_failed_probes_hold_the_batch_until_one_note_works() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let f = with_replies(move |body| {
        if count.fetch_add(1, Ordering::SeqCst) < 6 || body.contains("Tomatoes") {
            (500, json!({"error": "provider error"}))
        } else {
            (200, recovered())
        }
    })
    .await;
    let bad = f.note(BETA).await;
    f.note(ALPHA).await;
    f.note("A heron returned to the north pond near the bridge.")
        .await;
    for _ in 0..3 {
        assert_eq!(f.dream().await["hold_phase"], "extract");
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        6,
        "three batch attempts plus one probe per note"
    );
    assert!(f.facts().await.is_empty());
    let out = f.dream().await;
    assert_eq!(out.get("quarantined_ids"), Some(&json!([bad])), "{out:?}");
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
    done(&f, &out).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn automatic_dreams_share_a_pause_and_a_manual_run_can_recover() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let f = with_replies(move |_| match count.fetch_add(1, Ordering::SeqCst) {
        0 => (503, json!({"error": "service unavailable"})),
        _ => (200, recovered()),
    })
    .await;
    f.note(ALPHA).await;
    let mut config = (*f.svc.runtime_config()).clone();
    config.dream.extractor_source = "config".into();
    config.dream.extractor_mode = "primary".into();
    config.dream.extractor_base_url = Some(f.extractor.as_compat().unwrap().base_url.clone());
    config.dream.extractor_model = Some("m".into());
    let run = |trigger| {
        run_auto(
            &f.svc,
            Arc::new(config.clone()),
            f.ready.clone(),
            caller(),
            "fixture".into(),
            None,
            trigger,
        )
    };
    let held = run(Trigger::Sweep).await.unwrap();
    assert_eq!(held["hold_phase"], "extract", "{held}");
    f.note(BETA).await;
    for trigger in [Trigger::SessionEnd, Trigger::Sweep] {
        let out = run(trigger).await.unwrap();
        assert_eq!(out["skipped"], "extractor_backoff", "{out}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let out = run(Trigger::Rest).await.unwrap();
    assert_eq!(out["pulled"], 2);
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
    assert_eq!(run(Trigger::Sweep).await.unwrap()["pulled"], 0);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn only_an_explicit_input_refusal_can_set_aside_a_lone_note() {
    let mut calls = 0;
    let f = with_replies(move |_| {
        calls += 1;
        if calls <= 3 {
            (400, json!({"error": "unsupported parameter"}))
        } else {
            (
                400,
                json!({"error": {"message": "request (5000 tokens) exceeds the available context size (4096 tokens)"}}),
            )
        }
    })
    .await;
    let id = f.note(ALPHA).await;
    for _ in 0..5 {
        let out = f.dream().await;
        assert_eq!(out.get("hold_phase"), Some(&json!("extract")), "{out:?}");
    }
    let out = f.dream().await;
    assert_eq!(out.get("quarantined_ids"), Some(&json!([id])), "{out:?}");
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_lost_acknowledgement_does_not_confirm_a_quarantine() {
    let mut calls = 0;
    let f = with_replies(move |body| {
        if !body.contains("Tomatoes") {
            return (200, recovered());
        }
        calls += 1;
        if calls == 3 {
            // No claims to write, so the next transaction acknowledges the note.
            crate::txn::lost_answer::arm(1);
        }
        (200, json!("not valid JSON"))
    })
    .await;
    f.note(ALPHA).await;
    assert_eq!(f.dream().await["pulled"], 1);
    let id = f.note(BETA).await;
    for _ in 0..2 {
        assert_eq!(f.dream().await["hold_phase"], "extract");
    }
    let out = f.dream().await;
    assert_eq!(out["error"], "dream_ack_persist_failed", "{out:?}");
    assert!(!out.contains_key("quarantined_ids"));
    // startup_ci checks the daemon's stderr against this actual row ID.
    println!("fixture note ID: {id}");
    assert_eq!(
        f.rows(&format!("SELECT dream_state FROM entries WHERE id={id}"))
            .await,
        ["acknowledged"]
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn two_unexplained_refusals_cannot_hide_a_readable_third_note() {
    let f = with_replies(|body| {
        if body.contains("Tomatoes") || body.contains("heron") {
            (500, json!({"error": "provider error"}))
        } else {
            (200, recovered())
        }
    })
    .await;
    let first = f.note(BETA).await;
    let second = f
        .note("A heron returned to the north pond near the bridge.")
        .await;
    f.note(ALPHA).await;
    for _ in 0..2 {
        assert_eq!(f.dream().await["hold_phase"], "extract");
    }
    let out = f.dream().await;
    assert_eq!(out.get("quarantined_ids"), Some(&json!([first, second])));
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
    done(&f, &out).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn disabling_and_reenabling_dreams_clears_the_pause() {
    let mut calls = 0;
    let f = with_replies(move |_| {
        calls += 1;
        if calls == 1 {
            (503, json!({"error": "service unavailable"}))
        } else {
            (200, recovered())
        }
    })
    .await;
    f.note(ALPHA).await;
    let mut config = (*f.svc.runtime_config()).clone();
    config.dream.enabled = true;
    config.dream.extractor_source = "config".into();
    config.dream.extractor_mode = "primary".into();
    config.dream.extractor_base_url = Some(f.extractor.as_compat().unwrap().base_url.clone());
    config.dream.extractor_model = Some("m".into());
    f.svc.publish_config(config.clone());
    let run = || {
        run_auto(
            &f.svc,
            f.svc.runtime_config(),
            f.ready.clone(),
            caller(),
            "fixture".into(),
            None,
            Trigger::Sweep,
        )
    };
    assert_eq!(run().await.unwrap()["hold_phase"], "extract");
    let old = f.svc.runtime_config();
    config.memory.top_k += 1;
    f.svc.publish_config(config.clone());
    assert_eq!(run().await.unwrap()["skipped"], "extractor_backoff");
    config.dream.enabled = false;
    f.svc.publish_config(config.clone());
    config.dream.enabled = true;
    f.svc.publish_config(config);
    // A late failure from the old snapshot cannot restore the pause.
    f.ready.dream_run.pause(&old.dream, Instant::now());
    let answer = run().await.unwrap();
    assert_eq!(answer["pulled"], 1, "{answer}");
    assert_eq!(f.facts().await, ["Alpha Server|north"]);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn ambiguous_probes_pause_even_after_a_batch_input_error() {
    let f = with_replies(|body| {
        if body.contains("Tomatoes") && body.contains("Alpha Server") {
            (413, json!({"error": "request too large"}))
        } else {
            (500, json!({"error": "provider error"}))
        }
    })
    .await;
    f.note(BETA).await;
    f.note(ALPHA).await;
    for _ in 0..2 {
        let out = f.dream().await;
        assert_eq!(out["hold_phase"], "extract");
        assert!(!out.contains_key("retry_at"));
    }
    let out = f.dream().await;
    assert_eq!(out["hold_phase"], "extract");
    assert!(out.contains_key("retry_at"), "{out:?}");
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_outage_mid_isolation_leaves_every_note_pending_for_recovery() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let f = with_replies(move |_| match count.fetch_add(1, Ordering::SeqCst) {
        0..=2 => (413, json!({"error": "request too large"})),
        3 => (200, recovered()),
        4 => (503, json!({"error": "service unavailable"})),
        _ => (
            200,
            json!({"claims": [
                says("Alpha Server", "north", 1),
                says("Garden Bed", "planted", 2),
                says("Pond", "frozen", 3),
            ]}),
        ),
    })
    .await;
    f.note(ALPHA).await;
    f.note(BETA).await;
    f.note("The pond has frozen over beside the bridge.").await;
    let before = f.ready.cortex.snapshot().dream_cursor;
    for _ in 0..2 {
        assert_eq!(f.dream().await["hold_phase"], "extract");
    }
    let held = f.dream().await;
    assert_eq!(
        f.rows("SELECT dream_state FROM entries ORDER BY id").await,
        ["pending"; 3],
        "{held:?}"
    );
    assert_eq!(held["hold_phase"], "extract");
    assert_eq!(calls.load(Ordering::SeqCst), 5, "no third probe");
    assert!(f.facts().await.is_empty());
    assert_eq!(f.ready.cortex.snapshot().dream_cursor, before);

    let out = f.dream().await;
    assert_eq!(out["pulled"], 3);
    assert_eq!(
        f.facts().await,
        ["Alpha Server|north", "Garden Bed|planted", "Pond|frozen"]
    );
    done(&f, &out).await;
}
