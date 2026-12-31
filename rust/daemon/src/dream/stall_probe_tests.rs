//! When a healthy probe of the primary closes a stall, and when it must not
//! (the conductor's ruling for W187's second PR, 6 December 2026): the
//! decision is the tracker's, so these drive it on a fixed clock with the
//! probe's verdict passed in. One test opens a socket: the extract call's
//! timeout after connecting, which no stub can stand in for.

use serde_json::{Map, Value, json};

use super::{PrimaryProbe, RECOVERED_BY_DREAM, RECOVERED_BY_PROBE, StallTracker};
use crate::dream::stall_text::stall_notice_text_with;

const PRIMARY: &str = "http://host.docker.internal:8082/v1";
const FALLBACK: &str = "http://10.0.0.7:8083/v1";

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap()
}

fn primary_probe(cause: &str) -> PrimaryProbe {
    PrimaryProbe {
        reason: "extractor_unreachable".into(),
        cause: cause.into(),
        error: "/health connection refused".into(),
        detail: None,
        url: Some(PRIMARY.into()),
        fallback_resolves: true,
        provider: None,
        shim_user: None,
        shim_host: None,
    }
}

/// Two passes the fallback served because the primary probe failed.
fn fallback_serving() -> StallTracker {
    let mut t = StallTracker::default();
    let served = obj(json!({"pulled": 1}));
    let p = primary_probe("connection_refused");
    t.record_at(&served, true, Some(&p), Some(FALLBACK), 10.0);
    t.record_at(&served, true, Some(&p), Some(FALLBACK), 20.0);
    assert!(t.snapshot().0.is_object());
    t
}

/// Two failed passes of the extract call against `endpoint`.
fn hard(cause: &str, endpoint: &str) -> StallTracker {
    let mut t = StallTracker::default();
    let failed = obj(
        json!({"pulled": 1, "extractor_failed": true, "hold_phase": "extract",
        "extractor_error": {"reason": "extractor_error", "error": "HTTP 500", "cause": cause}}),
    );
    t.record_at(&failed, false, None, Some(endpoint), 10.0);
    t.record_at(&failed, false, None, Some(endpoint), 20.0);
    assert!(t.snapshot().0.is_object(), "{cause}");
    t
}

fn is_open(t: &StallTracker) -> bool {
    t.snapshot().0.is_object()
}

/// The fallback serving is closed by any healthy probe of the primary, even
/// with a pass due; the close is the probe's, not a dream's.
#[test]
fn a_healthy_probe_closes_a_fallback_stall_even_with_a_pass_due() {
    let mut t = fallback_serving();
    assert!(t.primary_answers_at(30.0, true, PRIMARY, 31.0));
    assert!(!is_open(&t));
    let last = t.snapshot().1;
    assert_eq!(last["recovered_by"], json!(RECOVERED_BY_PROBE));
    assert_eq!(last["recovered_at"], json!(31.0));
    // No dream extracted: the last success stays what it was.
    assert_eq!(t.last_success_at, None);
}

/// A hard stall whose cause a healthy probe disproves: a pass due is the
/// better witness and runs next, so it stays open; with nothing due the
/// probe closes it.
#[test]
fn a_disprovable_hard_stall_closes_only_when_no_pass_is_due() {
    let mut t = hard("connection_refused", PRIMARY);
    assert!(!t.primary_answers_at(30.0, true, PRIMARY, 31.0));
    assert!(is_open(&t));
    assert!(t.primary_answers_at(30.0, false, PRIMARY, 32.0));
    assert!(!is_open(&t));
    assert_eq!(t.snapshot().1["recovered_by"], json!(RECOVERED_BY_PROBE));
}

/// What the endpoint itself answered (a model it does not serve, an error,
/// a reply that is not one, output that is not JSON, a key the extract call
/// was refused) and what no pass recorded (overdue) are not disproved by a
/// healthy `/health` read, whatever is due.
#[test]
fn causes_a_health_check_cannot_disprove_stay_open() {
    for cause in [
        "model_not_served",
        "http_error",
        "bad_reply",
        "bad_output",
        "auth_refused",
        "unknown",
    ] {
        let mut t = hard(cause, PRIMARY);
        assert!(!t.primary_answers_at(30.0, false, PRIMARY, 31.0), "{cause}");
        assert!(is_open(&t), "{cause}");
    }
    let mut overdue = StallTracker::default();
    overdue.check_overdue_at(5, 1, true, 10.0, 0.0);
    overdue.check_overdue_at(5, 1, true, 10.0, 31.0);
    assert_eq!(overdue.snapshot().0["cause"], json!("overdue"));
    assert!(!overdue.primary_answers_at(40.0, false, PRIMARY, 41.0));
    assert!(is_open(&overdue));
}

/// The same `http_error`, classified by the primary's probe when the
/// fallback then failed too, is disproved by a healthy probe of that
/// primary: the source of the cause decides, not its name.
#[test]
fn a_cause_the_probe_classified_is_disproved_by_a_healthy_probe() {
    let mut t = StallTracker::default();
    let failed = obj(
        json!({"pulled": 1, "extractor_failed": true, "hold_phase": "extract",
        "extractor_error": {"reason": "extractor_error", "error": "HTTP 500",
            "cause": "http_error"}}),
    );
    let p = primary_probe("http_error");
    t.record_at(&failed, true, Some(&p), Some(FALLBACK), 10.0);
    t.record_at(&failed, true, Some(&p), Some(FALLBACK), 20.0);
    let stall = t.snapshot().0;
    assert_ne!(stall["reason"], json!("served_by_fallback"), "{stall}");
    assert!(!t.primary_answers_at(30.0, true, PRIMARY, 31.0));
    assert!(t.primary_answers_at(30.0, false, PRIMARY, 32.0));
}

/// A stall about another endpoint (forced fallback mode dials only the
/// fallback, while `dream_status` still probes the primary) is not closed
/// by the primary answering.
#[test]
fn a_probe_of_another_endpoint_closes_nothing() {
    let mut t = hard("connection_refused", FALLBACK);
    assert!(!t.primary_answers_at(30.0, false, PRIMARY, 31.0));
    assert!(is_open(&t));
    // The near misses: the same URL with userinfo, or written with a
    // trailing slash, is the same endpoint.
    for same in [
        "http://user:pw@host.docker.internal:8082/v1",
        "http://host.docker.internal:8082/v1/",
    ] {
        let mut t = hard("connection_refused", PRIMARY);
        assert!(t.primary_answers_at(30.0, false, same, 31.0), "{same}");
    }
}

/// A healthy answer to a probe that began before the latest recorded
/// failure says nothing about that failure.
#[test]
fn a_probe_older_than_the_last_failure_is_ignored() {
    let mut t = fallback_serving();
    assert!(!t.primary_answers_at(15.0, false, PRIMARY, 31.0));
    assert!(!t.primary_answers_at(20.0, false, PRIMARY, 31.0));
    assert!(is_open(&t));
    assert!(t.primary_answers_at(20.5, false, PRIMARY, 31.0));
}

/// Nothing open, nothing to close: a healthy probe changes no state.
#[test]
fn a_healthy_probe_without_a_stall_changes_nothing() {
    let mut t = StallTracker::default();
    let failed = obj(
        json!({"pulled": 1, "extractor_failed": true, "hold_phase": "extract",
        "extractor_error": {"reason": "extractor_error", "error": "timed out",
            "cause": "timeout"}}),
    );
    t.record_at(&failed, false, None, Some(PRIMARY), 10.0);
    assert!(!t.primary_answers_at(30.0, false, PRIMARY, 31.0));
    // The one failure still counts toward opening.
    t.record_at(&failed, false, None, Some(PRIMARY), 40.0);
    assert!(is_open(&t));
}

/// The recovery notice after a probe close is owed only for an announced
/// incident, says the endpoint answers but no dream has run, and is sent
/// once; a close by a dream keeps the old text.
#[test]
fn a_probe_close_owes_one_clear_notice_saying_no_dream_has_run() {
    let minute = |_: f64| "<m>".to_string();
    let mut t = fallback_serving();
    let (kind, _) = t.take_notice_at(6.0 * 3600.0, 21.0).unwrap();
    assert_eq!(kind, "begin");
    t.mark_noticed_at(kind, 21.0);
    assert!(t.primary_answers_at(30.0, false, PRIMARY, 31.0));
    let (kind, record) = t.take_notice_at(6.0 * 3600.0, 32.0).unwrap();
    assert_eq!(kind, "clear");
    assert_eq!(
        stall_notice_text_with(kind, &record, minute),
        "The primary dream extractor answers its health check again at <m> (was \
         served_by_fallback since <m>); no dream has run on it yet."
    );
    t.mark_noticed_at(kind, 32.0);
    assert!(t.take_notice_at(6.0 * 3600.0, 33.0).is_none());

    // Never announced: closed quietly.
    let mut quiet = fallback_serving();
    assert!(quiet.primary_answers_at(30.0, false, PRIMARY, 31.0));
    assert!(quiet.take_notice_at(6.0 * 3600.0, 32.0).is_none());

    // A hard stall's probe close names the extractor, not the primary.
    let mut hard_one = hard("timeout", PRIMARY);
    let (kind, _) = hard_one.take_notice_at(6.0 * 3600.0, 21.0).unwrap();
    hard_one.mark_noticed_at(kind, 21.0);
    assert!(hard_one.primary_answers_at(30.0, false, PRIMARY, 31.0));
    let (kind, record) = hard_one.take_notice_at(6.0 * 3600.0, 32.0).unwrap();
    assert!(
        stall_notice_text_with(kind, &record, minute)
            .starts_with("The dream extractor answers its health check again at <m>"),
    );

    // A dream that extracted closes it as before.
    let mut by_dream = fallback_serving();
    let (kind, _) = by_dream.take_notice_at(6.0 * 3600.0, 21.0).unwrap();
    by_dream.mark_noticed_at(kind, 21.0);
    by_dream.record_at(&obj(json!({"pulled": 1})), false, None, Some(PRIMARY), 30.0);
    let (kind, record) = by_dream.take_notice_at(6.0 * 3600.0, 31.0).unwrap();
    assert_eq!(record["recovered_by"], json!(RECOVERED_BY_DREAM));
    assert_eq!(by_dream.last_success_at, Some(30.0));
    assert_eq!(
        stall_notice_text_with(kind, &record, minute),
        "Dream extraction recovered at <m> (was served_by_fallback since <m>)."
    );
}

/// Flapping is bounded: after a probe close one failure does not reopen,
/// the second does, and the reopened stall is not announced again inside
/// the repeat window.
#[test]
fn a_flapping_primary_reopens_after_two_failures_and_stays_quiet() {
    let repeat = 6.0 * 3600.0;
    let mut t = fallback_serving();
    let (kind, _) = t.take_notice_at(repeat, 21.0).unwrap();
    t.mark_noticed_at(kind, 21.0);
    assert!(t.primary_answers_at(30.0, false, PRIMARY, 31.0));
    t.mark_noticed_at("clear", 32.0);
    let served = obj(json!({"pulled": 1}));
    let p = primary_probe("connection_refused");
    t.record_at(&served, true, Some(&p), Some(FALLBACK), 40.0);
    assert!(!is_open(&t));
    t.record_at(&served, true, Some(&p), Some(FALLBACK), 50.0);
    assert!(is_open(&t));
    assert!(t.take_notice_at(repeat, 60.0).is_none());
    assert!(t.take_notice_at(repeat, 21.0 + repeat).is_some());
}

/// With `extractor_mode` `fallback` the stall is about the fallback alone,
/// so a healthy primary closes nothing, even at the same URL.
#[test]
fn a_fallback_only_stall_is_never_closed_by_the_primarys_probe() {
    let failed = obj(
        json!({"pulled": 1, "extractor_failed": true, "hold_phase": "extract",
        "extractor_error": {"reason": "extractor_error", "error": "connection refused",
        "cause": "connection_refused"}}),
    );
    let mut t = StallTracker::default();
    t.record_role_at(
        &failed,
        false,
        None,
        Some(PRIMARY),
        super::StallSettings {
            fallback_only: true,
            ..Default::default()
        },
        10.0,
    );
    t.record_role_at(
        &failed,
        false,
        None,
        Some(PRIMARY),
        super::StallSettings {
            fallback_only: true,
            ..Default::default()
        },
        20.0,
    );
    assert!(is_open(&t));
    assert!(!t.primary_answers_at(30.0, false, PRIMARY, 31.0));
    assert!(is_open(&t));
}

/// Two failed passes of the extract call against the primary whose
/// transport failure struck after connecting (`connected`) or before.
fn hard_transport(cause: &str, connected: bool) -> StallTracker {
    let mut t = StallTracker::default();
    let mut err = json!({"reason": "extractor_unreachable", "error": "timed out",
        "cause": cause});
    if connected {
        err["connected"] = json!(true);
    }
    let failed = obj(json!({"pulled": 1, "extractor_failed": true,
        "hold_phase": "extract", "extractor_error": err}));
    t.record_at(&failed, false, None, Some(PRIMARY), 10.0);
    t.record_at(&failed, false, None, Some(PRIMARY), 20.0);
    assert!(is_open(&t), "{cause}");
    t
}

/// A healthy probe disproves only a failure to reach the endpoint (the
/// conductor's ruling): a refused connection and an unresolved host always,
/// a timeout or an unreachable endpoint only when it struck while
/// connecting. A read-phase timeout or a reset after connecting waits for
/// the dream.
#[test]
fn only_a_failure_to_reach_the_endpoint_is_disproved() {
    for cause in ["connection_refused", "unresolved", "timeout", "unreachable"] {
        let mut t = hard_transport(cause, false);
        assert!(t.primary_answers_at(30.0, false, PRIMARY, 31.0), "{cause}");
    }
    for cause in ["timeout", "unreachable"] {
        let mut t = hard_transport(cause, true);
        assert!(!t.primary_answers_at(30.0, false, PRIMARY, 31.0), "{cause}");
        assert!(is_open(&t), "{cause}");
    }
}

/// A signed-out CLI the primary's probe named, met by the extract call in
/// `primary` mode, is the probe's classification: a healthy probe with
/// nothing due disproves it. A pass due still waits.
#[test]
fn a_signed_out_cli_the_probe_named_is_disproved_by_a_healthy_probe() {
    let mut t = StallTracker::default();
    let failed = obj(json!({"pulled": 1, "extractor_failed": true,
        "hold_phase": "extract",
        "extractor_error": {"reason": "login_expired", "error": "HTTP 401",
            "cause": "auth_refused"}}));
    let p = PrimaryProbe {
        reason: "login_expired".into(),
        provider: Some("claude".into()),
        shim_user: Some("root".into()),
        ..primary_probe("signed_out")
    };
    t.record_at(&failed, false, Some(&p), Some(PRIMARY), 10.0);
    t.record_at(&failed, false, Some(&p), Some(PRIMARY), 20.0);
    assert_eq!(t.snapshot().0["cause"], json!("signed_out"));
    assert!(!t.primary_answers_at(30.0, true, PRIMARY, 31.0));
    assert!(t.primary_answers_at(30.0, false, PRIMARY, 32.0));
}

/// A probe-classified cause does not outlive the failure it named: once the
/// extract call fails on its own (an error the endpoint answered), a
/// healthy probe no longer closes the stall.
#[test]
fn a_probe_classified_cause_is_forgotten_when_the_extract_call_fails() {
    let mut t = StallTracker::default();
    let p = primary_probe("connection_refused");
    t.record_at(
        &obj(json!({"pulled": 1})),
        true,
        Some(&p),
        Some(FALLBACK),
        5.0,
    );
    let failed = obj(json!({"pulled": 1, "extractor_failed": true,
        "hold_phase": "extract",
        "extractor_error": {"reason": "extractor_error", "error": "HTTP 500",
            "cause": "http_error"}}));
    t.record_at(&failed, false, None, Some(PRIMARY), 10.0);
    t.record_at(&failed, false, None, Some(PRIMARY), 20.0);
    assert_eq!(t.snapshot().0["cause"], json!("http_error"));
    assert!(!t.primary_answers_at(30.0, false, PRIMARY, 31.0));
    assert!(is_open(&t));
}

/// No probe closes a stall while a dream pass runs: its record is the
/// better witness and may be a failure the probe began too early to see.
#[test]
fn no_probe_closes_a_stall_while_a_pass_runs() {
    for mut t in [fallback_serving(), hard("connection_refused", PRIMARY)] {
        t.pass_started();
        assert!(!t.primary_answers_at(30.0, false, PRIMARY, 31.0));
        assert!(is_open(&t));
        t.pass_ended();
        assert!(t.primary_answers_at(30.0, false, PRIMARY, 32.0));
    }
}

/// An incident a probe closed while its first notice was on the way was
/// announced after all: its recovery notice is owed, once.
#[test]
fn a_close_during_the_first_notice_still_owes_the_clear() {
    let repeat = 6.0 * 3600.0;
    let mut t = fallback_serving();
    let (kind, sent) = t.take_notice_at(repeat, 21.0).unwrap();
    assert_eq!(kind, "begin");
    // The probe closes it before the notice's delivery is marked.
    assert!(t.primary_answers_at(21.5, false, PRIMARY, 22.0));
    t.mark_noticed_sent_at(kind, &sent, 23.0);
    let (kind, record) = t.take_notice_at(repeat, 24.0).unwrap();
    assert_eq!(kind, "clear");
    assert_eq!(record["recovered_by"], json!(RECOVERED_BY_PROBE));
    t.mark_noticed_sent_at(kind, &record, 25.0);
    assert!(t.take_notice_at(repeat, 26.0).is_none());
    // A notice for an incident that is still open marks it as before.
    let mut open = fallback_serving();
    let (kind, sent) = open.take_notice_at(repeat, 21.0).unwrap();
    open.mark_noticed_sent_at(kind, &sent, 22.0);
    assert!(open.take_notice_at(repeat, 23.0).is_none());
}

/// The sweep's tick probes the primary itself only when its status made no
/// probe (no fallback), nothing is due and a primary URL is set.
#[test]
fn the_tick_probes_only_an_unprobed_primary_with_nothing_due() {
    let probe = |status: Value| crate::dream::ticks::primary_to_probe(&status).map(str::to_string);
    assert_eq!(
        probe(json!({"would_fire": false, "primary_healthy": null, "primary_url": PRIMARY})),
        Some(PRIMARY.to_string())
    );
    assert_eq!(
        probe(json!({"would_fire": false, "primary_url": PRIMARY})),
        Some(PRIMARY.to_string())
    );
    for status in [
        json!({"would_fire": true, "primary_healthy": null, "primary_url": PRIMARY}),
        json!({"would_fire": false, "primary_healthy": true, "primary_url": PRIMARY}),
        json!({"would_fire": false, "primary_healthy": false, "primary_url": PRIMARY}),
        json!({"would_fire": false, "primary_healthy": null, "primary_url": ""}),
        json!({"would_fire": false, "primary_healthy": null}),
    ] {
        assert_eq!(probe(status.clone()), None, "{status}");
    }
}

/// The extract call's `connected` reaches the stall through the dream
/// result's `extractor_error`, and only when it is true.
#[test]
fn a_failure_after_connecting_is_carried_to_the_stall() {
    use crate::dream::extractor::{Cause, ExtractFailure, ExtractorError};
    let failure = |connected: bool| {
        let e = ExtractFailure::Extractor(ExtractorError {
            message: "extract failed: timed out".into(),
            auth_failure: false,
            redacted_auth_words: false,
            cause: Cause::Timeout,
            detail: None,
            model_unserved: None,
            codex_refused: false,
            input_too_long: false,
            read: None,
            connected,
        });
        super::classify(&e).json()
    };
    assert_eq!(failure(true)["connected"], json!(true));
    assert!(failure(false).get("connected").is_none());
    for (connected, closes) in [(true, false), (false, true)] {
        let failed = obj(json!({"pulled": 1, "extractor_failed": true,
            "hold_phase": "extract", "extractor_error": failure(connected)}));
        let mut t = StallTracker::default();
        t.record_at(&failed, false, None, Some(PRIMARY), 10.0);
        t.record_at(&failed, false, None, Some(PRIMARY), 20.0);
        assert_eq!(t.snapshot().0["cause"], json!("timeout"));
        assert_eq!(
            t.primary_answers_at(30.0, false, PRIMARY, 31.0),
            closes,
            "connected {connected}"
        );
    }
}

/// A request timeout after the connection was made, on a real socket (a
/// listener that accepts and never answers, and says it accepted): the
/// extract call records `timeout` with `connected: true`, so a healthy
/// probe of the same endpoint does not close the stall. The connect-phase
/// side (a timeout before connecting) cannot be produced reliably on a
/// loopback socket.
#[tokio::test]
async fn a_timeout_after_connecting_on_a_real_socket_never_closes_on_a_probe() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!(
        "http://127.0.0.1:{}/v1",
        listener.local_addr().unwrap().port()
    );
    let (accepted, accepts) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Accepted and held open, never answered.
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            let _ = accepted.send(());
            held.push(stream);
        }
    });
    let compat = crate::dream::extractor::Compat::new(&base, "m", None, 7, 0.5, None);
    let Err(e) = compat.extract(&["n".to_string()], &[], None, &[]).await else {
        panic!("a listener that never answers gave a reply");
    };
    assert!(
        accepts
            .recv_timeout(std::time::Duration::from_secs(5))
            .is_ok(),
        "the listener never accepted the connection"
    );
    let err = super::classify(&e).json();
    assert_eq!(err["cause"], json!("timeout"), "{err}");
    assert_eq!(err["connected"], json!(true), "{err}");
    let failed = obj(json!({"pulled": 1, "extractor_failed": true,
        "hold_phase": "extract", "extractor_error": err}));
    let mut t = StallTracker::default();
    t.record_at(&failed, false, None, Some(&base), 10.0);
    t.record_at(&failed, false, None, Some(&base), 20.0);
    assert!(!t.primary_answers_at(30.0, false, &base, 31.0));
    assert!(is_open(&t));
}

/// A stall the overdue rule opened waits for a dream: it may carry an
/// earlier failure's cause (one counted failure, no stall yet), and a
/// healthy probe closes it neither as a hard stall nor as a soft one. A
/// dream that extracts clears the mark.
#[test]
fn a_stall_the_overdue_rule_opened_waits_for_a_dream() {
    let refused = obj(json!({"pulled": 1, "extractor_failed": true,
        "hold_phase": "extract", "extractor_error": {"reason": "extractor_unreachable",
            "error": "connection refused", "cause": "connection_refused"}}));
    let served = obj(json!({"pulled": 1}));
    let p = primary_probe("connection_refused");
    for (case, earlier, by_fallback, probe) in [
        ("hard", &refused, false, None),
        ("soft", &served, true, Some(&p)),
    ] {
        let mut t = StallTracker::default();
        let endpoint = if by_fallback { FALLBACK } else { PRIMARY };
        t.record_at(earlier, by_fallback, probe, Some(endpoint), 10.0);
        assert!(!is_open(&t), "{case}: one failure opens nothing");
        t.check_overdue_at(5, 1, true, 60.0, 100.0);
        t.check_overdue_at(5, 1, true, 60.0, 100.0 + 3.0 * 60.0 + 1.0);
        let stall = t.snapshot().0;
        assert!(stall.is_object(), "{case}: the overdue rule opened it");
        assert_eq!(stall["cause"], json!("connection_refused"), "{case}");
        assert!(!t.probe_could_close(false, PRIMARY), "{case}");
        assert!(
            !t.primary_answers_at(300.0, false, PRIMARY, 301.0),
            "{case}"
        );
        assert!(is_open(&t), "{case}");
        // A dream that extracts closes it and clears the mark: the next
        // stall, opened by two failures, is closable again.
        t.record_at(
            &obj(json!({"pulled": 1})),
            false,
            None,
            Some(PRIMARY),
            400.0,
        );
        assert!(!is_open(&t), "{case}");
        t.record_at(&refused, false, None, Some(PRIMARY), 410.0);
        t.record_at(&refused, false, None, Some(PRIMARY), 420.0);
        assert!(t.primary_answers_at(430.0, false, PRIMARY, 431.0), "{case}");
    }
}

/// The overdue mark is the overdue rule's only while no pass has recorded
/// the stall's cause: both endpoints down (the passes error before they
/// record), the overdue rule opens the stall; the fallback returns and its
/// passes record `served_by_fallback`; the backlog drains; then the
/// primary answers and the probe closes it.
#[test]
fn an_overdue_stall_a_later_pass_recorded_closes_on_a_probe() {
    let mut t = StallTracker::default();
    let down = obj(json!({"pulled": 0, "error": "both extractors down"}));
    t.record_at(&down, false, None, Some(PRIMARY), 10.0);
    t.check_overdue_at(5, 1, true, 60.0, 100.0);
    t.check_overdue_at(5, 1, true, 60.0, 100.0 + 3.0 * 60.0 + 1.0);
    assert_eq!(t.snapshot().0["cause"], json!("overdue"));
    assert!(!t.probe_could_close(false, PRIMARY), "the overdue rule's");
    let served = obj(json!({"pulled": 1}));
    let p = primary_probe("connection_refused");
    t.record_at(&served, true, Some(&p), Some(FALLBACK), 300.0);
    let stall = t.snapshot().0;
    assert_eq!(stall["reason"], json!("served_by_fallback"), "{stall}");
    t.check_overdue_at(0, 1, false, 60.0, 310.0);
    assert!(t.primary_answers_at(320.0, false, PRIMARY, 321.0));
    assert_eq!(t.snapshot().1["recovered_by"], json!(RECOVERED_BY_PROBE));
}

/// `dream_status` applies its own probe's answer only when it is healthy,
/// before its snapshot, so `primary_healthy` and the stall it returns are
/// one view; a failed or absent probe changes nothing and reads the bank
/// for nothing, and a pass due (`would_fire`, or one that became due since
/// the status read it) still keeps a hard stall open.
#[test]
fn dream_status_applies_only_a_healthy_answer_before_its_snapshot() {
    use std::cell::Cell;
    use std::sync::Mutex;
    let view = StallTracker::status_view_at;
    let read = Cell::new(0);
    let newly_due = |due: bool| {
        let read = &read;
        move || {
            read.set(read.get() + 1);
            due
        }
    };
    let nothing = (0, 1, false, 600.0);
    for healthy in [None, Some(json!(null)), Some(json!(false))] {
        let m = Mutex::new(fallback_serving());
        let (stall, _) = view(
            &m,
            healthy.as_ref(),
            Some(PRIMARY),
            30.0,
            newly_due(false),
            nothing,
            31.0,
        );
        assert!(stall.is_object(), "{healthy:?}");
    }
    let m = Mutex::new(fallback_serving());
    let (stall, last) = view(
        &m,
        Some(&json!(true)),
        None,
        30.0,
        newly_due(false),
        nothing,
        31.0,
    );
    assert!(
        stall.is_object(),
        "no primary URL, nothing to close: {last}"
    );
    assert_eq!(read.get(), 0, "only a healthy answer reads the bank");
    let (stall, last) = view(
        &m,
        Some(&json!(true)),
        Some(PRIMARY),
        30.0,
        newly_due(false),
        nothing,
        31.0,
    );
    assert!(stall.is_null(), "{stall}");
    assert_eq!(last["recovered_by"], json!(RECOVERED_BY_PROBE));
    for (case, newly, would_fire) in [("would_fire", false, true), ("newly due", true, false)] {
        let h = Mutex::new(hard("connection_refused", PRIMARY));
        let (stall, _) = view(
            &h,
            Some(&json!(true)),
            Some(PRIMARY),
            30.0,
            newly_due(newly),
            (0, 1, would_fire, 600.0),
            31.0,
        );
        assert!(
            stall.is_object(),
            "{case}: a pass due keeps a hard stall open"
        );
    }
}

/// The sweep's probe: sent only when its answer could close the stall,
/// never while a pass runs; a failed answer clears nothing; a pass due,
/// read after the answer, keeps a hard stall open; a failure recorded
/// while the probe ran makes its answer too old; otherwise a healthy
/// answer closes it.
#[tokio::test]
async fn the_ticks_probe_applies_only_a_healthy_answer_it_could_use() {
    use crate::dream::ticks::probe_for_stall;
    use std::cell::Cell;
    use std::sync::Mutex;
    let sent = Cell::new(0);
    let answer = |healthy: bool| {
        let sent = &sent;
        move || {
            sent.set(sent.get() + 1);
            async move { healthy }
        }
    };
    // Nothing to close, or a pass running: no probe is sent.
    let none = Mutex::new(StallTracker::default());
    assert!(!probe_for_stall(&none, PRIMARY, answer(true), || false).await);
    let running = Mutex::new(hard("connection_refused", PRIMARY));
    running.lock().unwrap().pass_started();
    assert!(!probe_for_stall(&running, PRIMARY, answer(true), || false).await);
    assert_eq!(sent.get(), 0);
    // A failed probe does not clear it.
    let m = Mutex::new(hard("connection_refused", PRIMARY));
    assert!(!probe_for_stall(&m, PRIMARY, answer(false), || false).await);
    assert!(is_open(&m.lock().unwrap()));
    // A pass that became due during the probe keeps it open: `due` is read
    // after the answer, so it sees what the probe's wait let happen.
    let became_due = Cell::new(false);
    let due_meanwhile = || {
        sent.set(sent.get() + 1);
        became_due.set(true);
        async { true }
    };
    assert!(!probe_for_stall(&m, PRIMARY, due_meanwhile, || became_due.get()).await);
    assert!(is_open(&m.lock().unwrap()));
    // A failure recorded while the probe ran: its answer is too old.
    let failed = obj(json!({"pulled": 1, "extractor_failed": true,
        "hold_phase": "extract", "extractor_error": {"reason": "extractor_unreachable",
            "error": "connection refused", "cause": "connection_refused"}}));
    let fails_meanwhile = || {
        let now = crate::episodes::now();
        m.lock()
            .unwrap()
            .record_at(&failed, false, None, Some(PRIMARY), now);
        async { true }
    };
    assert!(!probe_for_stall(&m, PRIMARY, fails_meanwhile, || false).await);
    assert!(is_open(&m.lock().unwrap()));
    // A healthy answer with nothing due closes it.
    let fresh = Mutex::new(hard("connection_refused", PRIMARY));
    assert!(probe_for_stall(&fresh, PRIMARY, answer(true), || false).await);
    assert!(!is_open(&fresh.lock().unwrap()));
    assert_eq!(sent.get(), 3);
}

/// A dream pass is counted from its start until it is recorded (under the
/// same lock), until it ends, or until the sweep drops it mid-flight at
/// shutdown.
#[tokio::test]
async fn a_pass_is_counted_until_it_ends_or_is_dropped() {
    use std::sync::Mutex;
    let m = Mutex::new(fallback_serving());
    let closable = || m.lock().unwrap().probe_could_close(false, PRIMARY);
    {
        let _pass = super::InFlight::begin(&m);
        assert!(!closable());
    }
    assert!(closable());
    let pass = super::InFlight::begin(&m);
    pass.record(|t| {
        assert!(
            !t.probe_could_close(false, PRIMARY),
            "counted at its record"
        );
        let served = obj(json!({"pulled": 1}));
        t.record_at(
            &served,
            true,
            Some(&primary_probe("connection_refused")),
            Some(FALLBACK),
            30.0,
        );
    });
    assert_eq!(m.lock().unwrap().failures, 3, "the record was applied");
    assert!(closable(), "a recorded pass is no longer counted");
    {
        let pass = async {
            let _pass = super::InFlight::begin(&m);
            std::future::pending::<()>().await;
        };
        tokio::pin!(pass);
        tokio::select! {
            biased;
            _ = &mut pass => unreachable!(),
            _ = tokio::task::yield_now() => {}
        }
        assert!(!closable(), "counted while it runs");
    }
    assert!(closable(), "a dropped pass is no longer counted");
}

/// What makes a pass due after the mark: a memory stored at or after it,
/// or a change in how many wait for a dream (a reinstated memory keeps its
/// old time); a memory stored before it, or one the dream skips, does not.
#[test]
fn a_pass_is_due_after_a_store_or_a_reinstatement_since_the_mark() {
    use crate::bank::Entry;
    use crate::dream::ticks::DueMark;
    let cfg = crate::config::DreamConfig::default();
    let entry = |ts: f64, state: &str| Entry {
        ts,
        dream_state: Some(state.into()),
        ..Entry::default()
    };
    let before = || vec![entry(50.0, "pending"), entry(60.0, "dreamed")];
    let with = |extra: Entry| {
        let mut entries = before();
        entries.push(extra);
        entries
    };
    let mark = DueMark::of(&before(), &cfg, 100.0);
    assert!(!mark.passed_over(&before(), &cfg));
    // A store at the mark while a pass took another: the count is the
    // same, and only the stored time shows it.
    let stored = vec![
        entry(50.0, "dreamed"),
        entry(60.0, "dreamed"),
        entry(100.0, "pending"),
    ];
    assert!(mark.passed_over(&stored, &cfg), "a store at the mark");
    let reinstated = with(entry(10.0, "pending"));
    assert!(mark.passed_over(&reinstated, &cfg), "a reinstatement");
    let old_done = with(entry(10.0, "dreamed"));
    assert!(!mark.passed_over(&old_done, &cfg), "nothing new to dream");
}
