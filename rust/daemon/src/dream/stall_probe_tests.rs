//! When a healthy probe of the primary closes a stall, and when it must not
//! (the conductor's ruling for W187's second PR, 6 December 2026): the
//! decision is the tracker's, so these drive it on a fixed clock with the
//! probe's verdict passed in, and no test here opens a socket.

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
/// a reply that is not one, output that is not JSON, a refused key) and
/// what no pass recorded (overdue) are not disproved by a keyless `/health`
/// read, whatever is due.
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
    t.record_role_at(&failed, false, None, Some(PRIMARY), true, 10.0);
    t.record_role_at(&failed, false, None, Some(PRIMARY), true, 20.0);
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
