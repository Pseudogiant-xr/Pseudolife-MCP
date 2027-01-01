//! `run_auto`'s pre-flight (`pre_flight`): the single flight is taken before the
//! extractor is built, so a caller the flight refuses never builds (in
//! `auto` mode with a fallback, never probes the primary's `/health`) and
//! never overwrites the running dream's `last_dream_extractor`; and the
//! flight is free again however the pre-flight or the pass ends.
//!
//! The builder is injected and counted, so these tests open no socket.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::dream::extractor::Compat;
use crate::dream::flight::skipped_reply;

/// A builder that counts its calls and returns the no-op extractor as
/// the primary (what a lone pass with no endpoint builds).
fn counted(calls: &AtomicUsize) -> impl FnOnce() -> std::future::Ready<Result<Built, String>> + '_ {
    move || {
        calls.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok((Extractor::NoOp, "primary", None)))
    }
}

fn record(state: &RunState) -> Option<Value> {
    state.last_dream_extractor.lock().unwrap().clone()
}

fn flying<'a>(s: Start<'a>) -> (Flight<'a>, Built, Option<String>) {
    match s {
        Start::Flying(flight, built, base_url) => (flight, built, base_url),
        Start::Refused(r) => panic!("refused: {r:?}"),
        Start::NoExtractor(e) => panic!("no extractor: {e}"),
    }
}

/// The issue's regression: with a flight held, a second pass returns the
/// skip without building (so without dialling) and leaves the running
/// dream's extractor record alone; its reply is exactly the skip reply.
#[tokio::test]
async fn a_refused_pass_builds_nothing_and_keeps_the_extractor_record() {
    let state = RunState::default();
    let running_record =
        json!({"which": "fallback", "base_url": "http://10.0.0.7:8083/v1", "at": 5.0});
    *state.last_dream_extractor.lock().unwrap() = Some(running_record.clone());
    let held = state.flight.begin(Trigger::Sweep, 5.0).unwrap();
    let calls = AtomicUsize::new(0);
    let Start::Refused(reply) = pre_flight(
        &state,
        &DreamConfig::default(),
        Trigger::Rest,
        None,
        counted(&calls),
    )
    .await
    else {
        panic!("a second flight was granted");
    };
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the refused pass built an extractor"
    );
    assert_eq!(
        record(&state),
        Some(running_record),
        "the running dream's record moved"
    );
    // Byte for byte the flight's own skip reply for the running dream.
    let (running, _) = state.flight.view();
    let expected = {
        let Err(progress) = state.flight.begin(Trigger::Mcp, 6.0) else {
            panic!("the flight was free");
        };
        skipped_reply(&progress)
    };
    assert_eq!(reply, expected);
    assert_eq!(reply["running"], running);
    // The refused call never shows as running: the record is the holder's.
    assert_eq!(running["trigger"], json!("sweep"));
    assert_eq!(running["started_at"], json!(5.0));
    assert_eq!(
        reply.keys().collect::<Vec<_>>(),
        ["skipped", "pulled", "claims", "running", "detail"],
        "no extractor key: the refused call chose none"
    );
    drop(held);
    assert!(
        state.flight.view().0.is_null(),
        "running outlived its holder"
    );
}

/// The near miss: a lone pass still builds once, records the extractor it
/// built and holds the flight until the pass ends.
#[tokio::test]
async fn a_lone_pass_builds_records_and_holds_the_flight() {
    let state = RunState::default();
    let calls = AtomicUsize::new(0);
    let url = "http://10.0.0.7:8082/v1";
    let build = || {
        calls.fetch_add(1, Ordering::SeqCst);
        let compat = Compat::new(url, "stub-model", None, 256, 5.0, None);
        std::future::ready(Ok((Extractor::Compat(Box::new(compat)), "primary", None)))
    };
    let (flight, (_, which, _), base_url) =
        flying(pre_flight(&state, &DreamConfig::default(), Trigger::Mcp, None, build).await);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(which, "primary");
    assert_eq!(base_url.as_deref(), Some(url));
    let rec = record(&state).expect("recorded");
    assert_eq!(rec["which"], json!("primary"));
    assert_eq!(rec["base_url"], json!(url));
    assert!(rec["at"].is_number());
    assert_eq!(state.flight.view().0["trigger"], json!("mcp"));
    assert!(
        state.flight.begin(Trigger::Rest, 1.0).is_err(),
        "held while it runs"
    );
    flight.finish(&Ok(Map::new()));
    assert!(state.flight.view().0.is_null());
}

/// Two passes one after the other both build and run.
#[tokio::test]
async fn two_sequential_passes_both_run() {
    let state = RunState::default();
    let calls = AtomicUsize::new(0);
    for _ in 0..2 {
        let (flight, ..) = flying(
            pre_flight(
                &state,
                &DreamConfig::default(),
                Trigger::Sweep,
                None,
                counted(&calls),
            )
            .await,
        );
        flight.finish(&Ok(Map::new()));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(state.flight.view().1["outcome"], json!("finished"));
}

/// An extractor that cannot be built frees the flight, and neither the
/// last run nor the extractor record moves: no dream ran.
#[tokio::test]
async fn a_build_failure_frees_the_flight_and_records_nothing() {
    let state = RunState::default();
    let (flight, ..) = flying(
        pre_flight(
            &state,
            &DreamConfig::default(),
            Trigger::Sweep,
            None,
            counted(&AtomicUsize::new(0)),
        )
        .await,
    );
    flight.finish(&Ok(json!({"pulled": 2, "claims": 3})
        .as_object()
        .unwrap()
        .clone()));
    let (_, last_before) = state.flight.view();
    let record_before = record(&state);
    let failing = || std::future::ready(Err::<Built, _>("no fallback endpoint".to_string()));
    let Start::NoExtractor(e) = pre_flight(
        &state,
        &DreamConfig::default(),
        Trigger::Rest,
        None,
        failing,
    )
    .await
    else {
        panic!("the build failure was not reported");
    };
    assert_eq!(e, "no fallback endpoint");
    let (running, last) = state.flight.view();
    assert!(running.is_null(), "the flight is still held");
    assert_eq!(last, last_before);
    assert_eq!(record(&state), record_before);
    assert!(state.flight.begin(Trigger::Rest, 1.0).is_ok());
}

/// The flight `pre_flight` hands over, finished with an error as
/// `dream_run` finishes it when `run_locked` fails (`run_locked` itself
/// needs a bank, so this stops at the hand-over), ends as failed and frees.
#[tokio::test]
async fn a_handed_over_flight_finished_with_an_error_frees() {
    let state = RunState::default();
    let (flight, ..) = flying(
        pre_flight(
            &state,
            &DreamConfig::default(),
            Trigger::Sweep,
            None,
            counted(&AtomicUsize::new(0)),
        )
        .await,
    );
    flight.finish(&Err(ToolError::Internal(anyhow::anyhow!("boom"))));
    let (running, last) = state.flight.view();
    assert!(running.is_null());
    assert_eq!(last["outcome"], json!("failed"));
    assert!(state.flight.begin(Trigger::Sweep, 1.0).is_ok());
}

/// While the extractor is built (a slow probe), the flight is already
/// held: the status shows the pass as running, and a second caller is
/// refused without building. Dropping the pass mid-build (the sweep's pass
/// at shutdown) frees the flight.
#[tokio::test]
async fn the_flight_is_held_while_building_and_freed_when_the_pass_is_dropped() {
    let state = Arc::new(RunState::default());
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let s2 = state.clone();
    let pass = tokio::spawn(async move {
        let build = move || async move {
            let _ = entered_tx.send(());
            std::future::pending::<Result<Built, String>>().await
        };
        let _ = pre_flight(&s2, &DreamConfig::default(), Trigger::Sweep, None, build).await;
    });
    entered_rx.await.unwrap();
    let (running, _) = state.flight.view();
    assert_eq!(running["trigger"], json!("sweep"));
    assert_eq!(running["phase"], json!("pull"));
    let calls = AtomicUsize::new(0);
    assert!(matches!(
        pre_flight(
            &state,
            &DreamConfig::default(),
            Trigger::Rest,
            None,
            counted(&calls)
        )
        .await,
        Start::Refused(_)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        record(&state).is_none(),
        "nothing recorded before the build ends"
    );
    pass.abort();
    let _ = pass.await;
    assert!(
        state.flight.view().0.is_null(),
        "the dropped pass still holds the flight"
    );
    assert!(state.flight.begin(Trigger::Sweep, 1.0).is_ok());
}

/// Settings no extractor can be built from are answered before the flight,
/// as before this change: the error, never `dream_in_progress`, even while
/// another dream runs, and the status never shows the call as running.
#[tokio::test]
async fn an_unbuildable_extractor_answers_its_error_before_the_flight() {
    let state = RunState::default();
    let calls = AtomicUsize::new(0);
    let unbuildable = || Some("no fallback endpoint".to_string());
    let Start::NoExtractor(e) = pre_flight(
        &state,
        &DreamConfig::default(),
        Trigger::Rest,
        unbuildable(),
        counted(&calls),
    )
    .await
    else {
        panic!("the configuration error was not answered");
    };
    assert_eq!(e, "no fallback endpoint");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        state.flight.view(),
        (Value::Null, Value::Null),
        "the flight was taken"
    );
    let held = state.flight.begin(Trigger::Sweep, 5.0).unwrap();
    assert!(matches!(
        pre_flight(
            &state,
            &DreamConfig::default(),
            Trigger::Mcp,
            unbuildable(),
            counted(&calls)
        )
        .await,
        Start::NoExtractor(_)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    drop(held);
}

/// The settings check is the builder's own: `extractor_mode` `fallback`
/// with no fallback endpoint, and nothing else.
#[tokio::test]
async fn unbuildable_is_the_builders_configuration_error() {
    use crate::dream::extractor::{build_extractor_with_fallback_using, unbuildable};
    let none = |_: &str| None;
    for (mode, fallback, want) in [
        ("fallback", false, true),
        ("fallback", true, false),
        ("auto", false, false),
        ("primary", false, false),
    ] {
        let cfg = crate::config::DreamConfig {
            extractor_source: "config".into(),
            extractor_mode: mode.into(),
            fallback_base_url: fallback.then(|| "http://10.0.0.7:8083/v1".into()),
            fallback_model: fallback.then(|| "stub".into()),
            ..Default::default()
        };
        // `extractor_source: config`: the endpoints come from `cfg` alone,
        // so the process environment `unbuildable` reads cannot leak in.
        // `run_auto`'s check, against what the builder then does (no row
        // here dials anything: no probe without an auto-mode fallback).
        let got = unbuildable(&cfg);
        assert_eq!(got.is_some(), want, "{mode} fallback={fallback}");
        let built = build_extractor_with_fallback_using(&cfg, &none, 0.0).await;
        match got {
            Some(e) => assert_eq!(built.err(), Some(e), "{mode}: the builder's own error"),
            None => assert!(
                built.is_ok(),
                "{mode} fallback={fallback}: the builder failed"
            ),
        }
    }
}

/// The failure to read a reply's content, with the error class it left.
fn unreadable(class: &str) -> ExtractFailure {
    use crate::dream::extractor::{Cause, ExtractorError, ReadPart};
    ExtractFailure::Extractor(ExtractorError {
        message: "extract failed".into(),
        auth_failure: false,
        redacted_auth_words: false,
        cause: Cause::Other(class.into()),
        detail: None,
        model_unserved: None,
        codex_refused: false,
        input_too_long: false,
        read: Some(ReadPart::Content),
        connected: false,
    })
}

/// An unreadable answer counts against the memory only once the same service,
/// under the same settings, read another one.
#[test]
fn a_service_is_vouched_for_by_another_memory_alone() {
    let service = |url: &str, model: &str| {
        Extractor::Compat(Box::new(Compat::new(url, model, None, 512, 10.0, None)))
    };
    let state = RunState::default();
    let mut cfg = DreamConfig::default();
    let x = service("http://a/v1", "m");
    let blame = |cfg: &DreamConfig, x: &Extractor, ids: &[i64]| {
        state.blame(cfg, x, &unreadable("JSONDecodeError"), ids)
    };
    assert_eq!(blame(&cfg, &x, &[7]), Fault::Ambiguous);
    // Read, not acknowledged (its write failed), and pulled again.
    state.read(&cfg, &x, &[7]);
    assert_eq!(blame(&cfg, &x, &[7]), Fault::Ambiguous);
    // For several at once it is enough: the service can answer.
    assert_eq!(blame(&cfg, &x, &[7, 8]), Fault::Input);
    assert_eq!(blame(&cfg, &x, &[8]), Fault::Input);
    state.read(&cfg, &x, &[8, 9]);
    assert_eq!(blame(&cfg, &x, &[7]), Fault::Input);
    for other in [service("http://b/v1", "m"), service("http://a/v1", "n")] {
        assert_eq!(blame(&cfg, &other, &[3]), Fault::Ambiguous);
    }
    assert_eq!(
        state.blame(&cfg, &x, &unreadable("NewError"), &[3]),
        Fault::Service,
        "an unknown failure stays the service's"
    );
    let old = cfg.clone();
    cfg.revision = Arc::new(());
    assert_eq!(blame(&cfg, &x, &[3]), Fault::Ambiguous);
    // A dream that began before the save cannot vouch for the new settings.
    state.read(&old, &x, &[1, 2]);
    assert_eq!(blame(&cfg, &x, &[3]), Fault::Ambiguous);
}

/// A model that never answered is asked about one memory an attempt: the
/// newest that it did not fail on alone yet.
#[test]
fn a_service_that_read_nothing_is_asked_about_one_memory_at_a_time() {
    let state = RunState::default();
    let mut cfg = DreamConfig::default();
    let compat = Compat::new("http://a/v1", "m", None, 8, 1.0, None);
    let x = Extractor::Compat(Box::new(compat));
    let prose =
        |cfg: &DreamConfig, ids: &[i64]| state.blame(cfg, &x, &unreadable("StopIteration"), ids);
    let all = [1, 2, 3];
    assert_eq!(state.ask_alone(&cfg, &x, &all), None, "nothing failed yet");
    prose(&cfg, &all);
    assert_eq!(state.ask_alone(&cfg, &x, &[1]), None, "one memory waits");
    for (ids, want) in [
        (&all[..], 3),
        (&all, 2),
        // A newer one comes first.
        (&[1, 2, 3, 4], 4),
        (&[1, 2, 3, 4], 1),
        // Each failed alone: again from the newest.
        (&[1, 2, 3, 4], 4),
        (&[1, 2], 2),
    ] {
        let i = state.ask_alone(&cfg, &x, ids).unwrap();
        assert_eq!(ids[i], want, "{ids:?}");
        prose(&cfg, &ids[i..=i]);
    }
    state.read(&cfg, &x, &[1]);
    assert_eq!(state.ask_alone(&cfg, &x, &all), None, "it reads");

    cfg.revision = Arc::new(());
    prose(&cfg, &all);
    assert!(state.ask_alone(&cfg, &x, &all).is_some());
    cfg.revision = Arc::new(());
    assert_eq!(state.ask_alone(&cfg, &x, &all), None, "other settings");
}

/// A save ends the stall over a missing setting, or names the one that is
/// missing now. Any other stall it ends only by taking the extractor away.
#[test]
fn a_save_ends_the_stall_that_it_answers() {
    let set = |url: Option<&str>, model: Option<&str>, fallback: Option<&str>| DreamConfig {
        extractor_source: "config".into(),
        extractor_mode: "primary".into(),
        extractor_base_url: url.map(Into::into),
        extractor_model: model.map(Into::into),
        fallback_base_url: fallback.map(Into::into),
        ..Default::default()
    };
    let half = set(Some("http://a/v1"), None, None);
    for (saved, over) in [
        (set(Some("http://a/v1"), Some("m"), None), true),
        // No extractor at all is a choice.
        (set(None, None, None), true),
        (set(None, Some("m"), Some("http://b/v1")), false),
    ] {
        let mut tracker = StallTracker::default();
        record_missing(&mut tracker, &half);
        let since = tracker.snapshot().0["since"].clone();
        assert_eq!(tracker.snapshot().0["cause"], "missing_model");
        let (kind, sent) = tracker.take_notice(3600.0).unwrap();
        let text = stall_notice_text(kind, &sent);
        assert!(text.contains("no model name"), "{text}");
        tracker.mark_noticed(kind, &sent);
        tracker.settings_changed(&saved);
        if !over {
            assert_eq!(tracker.snapshot().0["cause"], "missing_url");
            assert_eq!(tracker.snapshot().0["since"], since);
            continue;
        }
        assert!(tracker.snapshot().0.is_null());
        assert_eq!(tracker.snapshot().1["since"], since);
        let (kind, sent) = tracker.take_notice(3600.0).unwrap();
        assert_eq!(kind, "clear");
        let text = stall_notice_text(kind, &sent);
        assert!(text.contains("settings changed"), "{text}");
    }

    let failed = json!({"extractor_failed": true, "extractor_error": {"cause": "timeout"}});
    let mut tracker = StallTracker::default();
    for _ in 0..2 {
        tracker.record(failed.as_object().unwrap(), false, None, None);
    }
    for saved in [&half, &set(Some("http://a/v1"), Some("m"), None)] {
        tracker.settings_changed(saved);
        assert_eq!(tracker.snapshot().0["cause"], "timeout");
    }
    tracker.settings_changed(&set(None, None, None));
    assert!(tracker.snapshot().0.is_null());
    assert_eq!(tracker.snapshot().1["recovered_by"], "settings");

    let mut tracker = StallTracker::default();
    record_missing(&mut tracker, &set(None, None, None));
    assert!(tracker.snapshot().0.is_null());
}

#[test]
fn the_automatic_pause_grows_to_an_hour_and_resets() {
    let state = RunState::default();
    let mut cfg = DreamConfig::default();
    let mut at = Instant::now();
    for delay in [600.0, 1200.0, 2400.0, 3600.0, 3600.0] {
        assert_eq!(state.pause(&cfg, at), delay);
        let next = at + Duration::from_secs_f64(delay);
        for trigger in [Trigger::SessionEnd, Trigger::Sweep] {
            assert_eq!(
                state.paused_for(&cfg, trigger, next - Duration::from_secs(1)),
                Some(1.0)
            );
            assert_eq!(state.paused_for(&cfg, trigger, next), None);
        }
        at = next;
    }
    cfg.revision = Arc::new(());
    assert_eq!(
        state.paused_for(&cfg, Trigger::Sweep, at - Duration::from_secs(1)),
        None
    );
    for trigger in [Trigger::Mcp, Trigger::Rest] {
        assert_eq!(state.pause(&cfg, at), 600.0);
        assert_eq!(state.paused_for(&cfg, trigger, at), None);
        assert_eq!(state.paused_for(&cfg, Trigger::SessionEnd, at), None);
    }
    cfg.sweep_interval_seconds = f64::NAN;
    assert_eq!(state.pause(&cfg, at), 600.0);
    assert_eq!(state.paused_for(&cfg, Trigger::SessionEnd, at), Some(600.0));
}
